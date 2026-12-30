//! The expression-result algebra of `static_truth.py`: folding, joins,
//! publication, subscription and unpacking over [`Results`].
//!
//! Python compares results by identity (`is`, `id()`) in its fast paths
//! and memo tables. Results here are hash-consed, so identity and semantic
//! equality coincide and those paths reduce to id comparisons.

use std::collections::HashMap;

use ruff_python_ast::{BoolOp, CmpOp, Operator, UnaryOp};

use crate::catalog_generated::OTHER_IDENTITY;
use crate::tree::{Node, NodeId, Tree};
use crate::value::{PyInt, Scalar};
use molt_python_identity::{IdentityMask, PythonIdentity};

use super::result::{
    DeferredSet, Fields, Item, Items, Kind, KindSet, MUTABLE_CLASS_PROOFS, ResultData, ResultId,
    Results,
};

/// Bounds checked before allocation: beyond them a fold forgets the
/// constant and keeps the exact kind and mandatory evaluation.
pub(super) const BINARY_FOLD_MAX_SEQUENCE_LENGTH: u64 = 4096;
pub(super) const BINARY_FOLD_MAX_INTEGER_BITS: u64 = 4096;

impl Scalar {
    /// Exact immutable operands only. Both expression facts and value flow
    /// pay the same bounds before allocating a concatenation or integer.
    pub(crate) fn fold_add(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Scalar::Str(a), Scalar::Str(b)) => {
                let length = a.len() as u64 + b.len() as u64;
                (length <= BINARY_FOLD_MAX_SEQUENCE_LENGTH).then(|| Scalar::Str(a.concat(b)))
            }
            (Scalar::Bytes(a), Scalar::Bytes(b)) => ((a.len() + b.len()) as u64
                <= BINARY_FOLD_MAX_SEQUENCE_LENGTH)
                .then(|| Scalar::Bytes([a.as_ref(), b.as_ref()].concat().into())),
            (a, b) => match (integer(a), integer(b)) {
                (Some(a), Some(b))
                    if a.bit_length().max(b.bit_length()) < BINARY_FOLD_MAX_INTEGER_BITS =>
                {
                    Some(Scalar::Int(a.add(&b)))
                }
                _ => None,
            },
        }
    }

    pub(crate) fn fold_unary(&self, op: UnaryOp) -> Option<Self> {
        match (op, self) {
            (UnaryOp::UAdd, Scalar::Bool(v)) => Some(Scalar::Int(PyInt::Small(i64::from(*v)))),
            (UnaryOp::UAdd, other @ (Scalar::Int(_) | Scalar::Float(_) | Scalar::Complex(..))) => {
                Some(other.clone())
            }
            (UnaryOp::USub, Scalar::Bool(v)) => Some(Scalar::Int(PyInt::Small(-i64::from(*v)))),
            (UnaryOp::USub, Scalar::Int(v)) => Some(Scalar::Int(v.neg())),
            (UnaryOp::USub, Scalar::Float(v)) => Some(Scalar::Float(-v)),
            (UnaryOp::USub, Scalar::Complex(re, im)) => Some(Scalar::Complex(-re, -im)),
            (UnaryOp::Invert, Scalar::Int(v)) => Some(Scalar::Int(v.invert())),
            _ => None,
        }
    }
}

/// Alternatives and inert facts that name no value symbol.
pub(super) fn non_symbol_identities() -> IdentityMask {
    PythonIdentity::OTHER.mask()
        | PythonIdentity::UNBOUND.mask()
        | PythonIdentity::INERT_VALUE.mask()
        | PythonIdentity::STATIC_FALSE.mask()
}

fn inert() -> IdentityMask {
    PythonIdentity::INERT_VALUE.mask()
}

/// A source-point result provider (`ExpressionResultLookup`): the binding
/// analysis's completed fact for a node, when it has one.
pub trait FactLookup {
    fn fact(&mut self, results: &mut Results, node: NodeId) -> Option<ResultId>;
}

impl Results {
    fn data(&self, result: ResultId) -> ResultData {
        self.get(result).clone()
    }

    fn value(&self, result: ResultId) -> Option<&Scalar> {
        self.get(result).value.as_ref().map(|key| &key.0)
    }

    /// `_expression_result_with_possible_provenance`.
    fn with_possible_provenance(
        &mut self,
        current: ResultId,
        identities: IdentityMask,
        element: Option<ResultId>,
    ) -> ResultId {
        let data = self.data(current);
        let mut fields = self.fields();
        fields.identities = identities;
        fields.exposes_module_globals = data.exposes_module_globals;
        fields.source_origins = data.source_origins;
        fields.exposed_source_origins = data.exposed_source_origins;
        fields.deferred = data.deferred;
        fields.exposed_deferred = data.exposed_deferred;
        fields.element = element;
        self.make(fields)
    }

    /// `expression_result_without_value_facts`: expire exact facts and keep
    /// possible canonical value provenance beside `OTHER`.
    pub fn without_value_facts(&mut self, result: ResultId) -> ResultId {
        if result == self.unknown {
            return result;
        }
        let mut enclosing = Vec::new();
        let mut current = result;
        loop {
            let data = self.get(current);
            let mut child = data.element;
            if child.is_none()
                && let Some(items) = data.items
            {
                child = self.sequence_element(&self.item_list(items));
            }
            match child {
                Some(child) if child != self.unknown => {
                    enclosing.push(current);
                    current = child;
                }
                _ => break,
            }
        }
        let mut projected: Option<ResultId> = None;
        loop {
            let data = self.get(current);
            let symbols = data.identities & !non_symbol_identities();
            // A cut child holds no value facts and must keep answering its
            // own elements, so it is already its widened form.
            let widened = if data.cut {
                current
            } else if symbols.is_empty()
                && !data.exposes_module_globals
                && projected.is_none()
                && self.keys(data.exposed_source_origins).is_empty()
                && self.deferred_set(data.exposed_deferred).is_empty()
            {
                self.unknown
            } else {
                self.with_possible_provenance(current, OTHER_IDENTITY | symbols, projected)
            };
            let Some(owner) = enclosing.pop() else {
                return widened;
            };
            projected = (widened != self.unknown).then_some(widened);
            current = owner;
        }
    }

    /// `static_binary_result`.
    pub fn binary(&mut self, left: ResultId, operator: Operator, right: ResultId) -> ResultId {
        let (left_data, right_data) = (self.data(left), self.data(right));
        if left_data.scalar_kinds.is_empty() || right_data.scalar_kinds.is_empty() {
            let joined = self.join(&[left, right]);
            return self.without_value_facts(joined);
        }
        if operator == Operator::Add
            && let (Some(lv), Some(rv)) = (&left_data.value, &right_data.value)
            && let Some(value) = lv.0.fold_add(&rv.0)
        {
            return self.scalar(value, true);
        }
        let mut kinds = KindSet::EMPTY;
        for left_kind in left_data.scalar_kinds.iter() {
            for right_kind in right_data.scalar_kinds.iter() {
                kinds = kinds.union(scalar_binary_kinds(
                    &left_data,
                    operator,
                    &right_data,
                    left_kind,
                    right_kind,
                ));
            }
        }
        let mut fields = self.fields();
        fields.scalar_kinds = kinds;
        fields.evaluation_required = true;
        fields.release_may_call = false;
        fields.identities = inert();
        self.make(fields)
    }

    /// `sequence_element_result`: join finite members without claiming a
    /// cardinality.
    pub fn sequence_element(&mut self, items: &[Item]) -> Option<ResultId> {
        let mut pending: Vec<Item> = items.to_vec();
        let mut expanded_seen: Vec<ResultId> = Vec::new();
        let mut elements: Vec<ResultId> = Vec::new();
        while let Some(item) = pending.pop() {
            if !item.expanded {
                elements.push(item.result);
                continue;
            }
            if expanded_seen.contains(&item.result) {
                continue;
            }
            expanded_seen.push(item.result);
            match self.get(item.result).items {
                None => {
                    let element = self.iterable_element(item.result).unwrap_or(self.unknown);
                    elements.push(element);
                }
                Some(members) => pending.extend(self.item_list(members).iter().copied()),
            }
        }
        (!elements.is_empty()).then(|| self.join(&elements))
    }

    /// `iterable_element_result`.
    pub fn iterable_element(&mut self, result: ResultId) -> Option<ResultId> {
        let data = self.get(result);
        if let Some(element) = data.element {
            return Some(element);
        }
        // A cut child summarizes nested contents: its elements are itself.
        if data.cut {
            return Some(result);
        }
        let intrinsic = match data.kind {
            Kind::Str => Some(Kind::Str),
            Kind::Bytes | Kind::Bytearray | Kind::Range => Some(Kind::Int),
            _ => None,
        };
        if let Some(kind) = intrinsic {
            let mut fields = self.fields();
            fields.kind = kind;
            fields.release_may_call = false;
            fields.identities = inert();
            return Some(self.make(fields));
        }
        let items = data.items?;
        let items = self.item_list(items);
        self.sequence_element(&items)
    }

    /// `_join_known_deferred_sets`: unknown dominates.
    fn join_known_deferred(&mut self, sets: &[Option<DeferredSet>]) -> Option<DeferredSet> {
        let mut merged = Vec::new();
        for set in sets {
            merged.extend_from_slice(self.deferred_set((*set)?));
        }
        Some(self.intern_deferred(merged))
    }

    /// `join_static_expression_results`: join control-flow alternatives.
    pub fn join(&mut self, results: &[ResultId]) -> ResultId {
        let Some(&first) = results.first() else {
            return self.unknown;
        };
        if results.iter().all(|result| *result == first) {
            return first;
        }
        let mut completed: HashMap<Vec<ResultId>, ResultId> = HashMap::new();
        let mut pending: Vec<(Vec<ResultId>, bool)> = vec![(results.to_vec(), false)];
        while let Some((current, expanded)) = pending.pop() {
            if completed.contains_key(&current) {
                continue;
            }
            let first = current[0];
            if current.iter().all(|result| *result == first) {
                completed.insert(current, first);
                continue;
            }
            // A cut absorbs its alternatives: the join is the cut of all of
            // them, which lies above each (and stops the element descent,
            // since a cut's element is itself).
            if current.iter().any(|result| self.get(*result).cut) {
                let cut = self.cut_of(&current);
                completed.insert(current, cut);
                continue;
            }
            let child_results: Option<Vec<ResultId>> = current
                .iter()
                .any(|result| self.get(*result).element.is_some())
                .then(|| {
                    current
                        .iter()
                        .map(|result| self.get(*result).element.unwrap_or(self.unknown))
                        .collect()
                });
            let positions = self.joinable_tuple_positions(&current);
            if !expanded {
                let missing: Vec<_> = child_results
                    .iter()
                    .chain(positions.iter().flatten())
                    .filter(|children| !completed.contains_key(*children))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    pending.push((current, true));
                    pending.extend(missing.into_iter().map(|children| (children, false)));
                    continue;
                }
            }
            let element = child_results.map(|key| completed[&key]);
            let joined_items = positions.zip(element).and_then(|(positions, element)| {
                // A positional projection earns an item vector only when it
                // distinguishes a position from the common element summary.
                if positions.iter().all(|key| completed[key] == element) {
                    return None;
                }
                let summary = self.get(element);
                let items: Option<Vec<_>> = positions
                    .iter()
                    .map(|key| {
                        let result = completed[key];
                        let mut position = self.data(result);
                        position.source_origins = summary.source_origins;
                        position.exposed_source_origins = summary.exposed_source_origins;
                        (&position == summary).then_some(Item {
                            result,
                            expanded: false,
                        })
                    })
                    .collect();
                items.map(|items| self.intern_items(items))
            });
            let joined = self.join_flat(&current, element, joined_items);
            completed.insert(current, joined);
        }
        completed[results]
    }

    /// An immutable tuple's known positions survive a join of equally sized,
    /// unexpanded layouts. Each output position depends only on that position
    /// in the alternatives. Keep the existing element summary for all
    /// non-provenance facts and for unknown or differently shaped layouts.
    fn joinable_tuple_positions(&self, current: &[ResultId]) -> Option<Vec<Vec<ResultId>>> {
        let first = self.get(current[0]);
        let first_items = first.items?;
        if first.kind != Kind::Tuple
            || current[1..]
                .iter()
                .all(|&id| self.get(id).items == Some(first_items))
        {
            return None;
        }
        // Without source origins there is no positional provenance to refine.
        if current
            .iter()
            .all(|&id| self.keys(self.get(id).exposed_source_origins).is_empty())
        {
            return None;
        }
        let members = self.item_list(first_items);
        if members.iter().any(|item| item.expanded) {
            return None;
        }
        let mut positions: Vec<_> = members.iter().map(|item| vec![item.result]).collect();
        for &id in &current[1..] {
            let alternative = self.get(id);
            if alternative.kind != Kind::Tuple {
                return None;
            }
            let items = self.item_list(alternative.items?);
            if items.len() != positions.len() || items.iter().any(|item| item.expanded) {
                return None;
            }
            for (position, item) in positions.iter_mut().zip(items.iter()) {
                position.push(item.result);
            }
        }
        Some(positions)
    }

    fn join_flat(
        &mut self,
        current: &[ResultId],
        element: Option<ResultId>,
        joined_items: Option<Items>,
    ) -> ResultId {
        let first = self.data(current[0]);
        let mut kind = first.kind;
        let mut scalar_kinds = first.scalar_kinds;
        let mut exact = first.value.is_some();
        let mut truth = first.truth;
        let mut evaluation_required = first.evaluation_required;
        let mut items = first.items;
        let mut release_may_call = first.release_may_call;
        let mut fresh_container = first.fresh_container;
        let mut length = first.length;
        let mut identities = first.identities;
        let mut exposes_module_globals = first.exposes_module_globals;
        let mut source_origins = self.keys(first.source_origins).to_vec();
        let mut exposed_source_origins = self.keys(first.exposed_source_origins).to_vec();
        let mut deferred = self.deferred_set(first.deferred).to_vec();
        let mut exposed_deferred = self.deferred_set(first.exposed_deferred).to_vec();
        let mut deferred_complete = first.deferred_complete;
        let mut class_call_proofs = first.class_call_proofs;
        let mut publication_release_stable = first.publication_release_stable;
        for alternative in &current[1..] {
            let alternative = self.data(*alternative);
            if kind != alternative.kind {
                kind = Kind::Unknown;
            }
            if !scalar_kinds.is_empty() {
                scalar_kinds = if alternative.scalar_kinds.is_empty() {
                    KindSet::EMPTY
                } else {
                    scalar_kinds.union(alternative.scalar_kinds)
                };
            }
            exact = exact
                && alternative.kind == first.kind
                && match (&alternative.value, &first.value) {
                    (Some(a), Some(b)) => same_scalar_value(&a.0, &b.0),
                    _ => false,
                };
            if truth != alternative.truth {
                truth = None;
            }
            if items != alternative.items {
                items = None;
            }
            if length != alternative.length {
                length = None;
            }
            evaluation_required |= alternative.evaluation_required;
            release_may_call |= alternative.release_may_call;
            fresh_container &= alternative.fresh_container;
            exposes_module_globals |= alternative.exposes_module_globals;
            identities |= alternative.identities;
            source_origins.extend_from_slice(self.keys(alternative.source_origins));
            exposed_source_origins.extend_from_slice(self.keys(alternative.exposed_source_origins));
            deferred.extend_from_slice(self.deferred_set(alternative.deferred));
            exposed_deferred.extend_from_slice(self.deferred_set(alternative.exposed_deferred));
            deferred_complete &= alternative.deferred_complete;
            class_call_proofs &= alternative.class_call_proofs;
            publication_release_stable &= alternative.publication_release_stable;
        }
        let attribute_hooks: Vec<_> = current
            .iter()
            .map(|result| self.get(*result).attribute_hooks)
            .collect();
        let instance_hooks: Vec<_> = current
            .iter()
            .map(|result| self.get(*result).instance_attribute_hooks)
            .collect();
        let mut fields: Fields = self.fields();
        fields.truth = truth;
        fields.value = if exact {
            first.value.map(|key| key.0)
        } else {
            None
        };
        if !exact {
            fields.strings = self.join_strings(current);
        }
        fields.kind = kind;
        fields.scalar_kinds = scalar_kinds;
        fields.evaluation_required = evaluation_required;
        fields.items = joined_items.or(items);
        fields.release_may_call = release_may_call;
        fields.fresh_container = fresh_container;
        fields.length = length;
        fields.element = element;
        fields.publication_release_stable = Some(publication_release_stable);
        fields.identities = identities;
        fields.exposes_module_globals = exposes_module_globals;
        fields.source_origins = self.intern_keys(source_origins);
        fields.exposed_source_origins = self.intern_keys(exposed_source_origins);
        fields.deferred = self.intern_deferred(deferred);
        fields.exposed_deferred = self.intern_deferred(exposed_deferred);
        fields.deferred_complete = deferred_complete;
        fields.attribute_hooks = self.join_known_deferred(&attribute_hooks);
        fields.instance_attribute_hooks = self.join_known_deferred(&instance_hooks);
        fields.class_call_proofs = class_call_proofs;
        self.make(fields)
    }

    /// `_expression_result_for_publication_shallow`: publish into a binding
    /// without inventing heap or alias custody.
    fn publication_shallow(&mut self, result: ResultId) -> ResultId {
        let data = self.data(result);
        let tuple_like = matches!(data.kind, Kind::Tuple | Kind::Frozenset);
        let unstable_immutable = tuple_like && !data.recursively_stable;
        if !data.kind.is_mutable() && !unstable_immutable {
            return result;
        }
        let truth = if tuple_like { data.truth } else { None };
        let length = if tuple_like { data.length } else { None };
        let release_may_call = !data.publication_release_stable;
        if data.truth == truth
            && data.value.is_none()
            && (tuple_like || data.items.is_none())
            && data.release_may_call == release_may_call
            && !data.fresh_container
            && data.length == length
        {
            return result;
        }
        let element = self.iterable_element(result);
        let mut fields = self.fields_of(result);
        fields.truth = truth;
        fields.value = None;
        fields.items = if tuple_like { data.items } else { None };
        fields.release_may_call = release_may_call;
        fields.fresh_container = false;
        fields.length = length;
        fields.element = element;
        self.make(fields)
    }

    /// `expression_result_for_publication`.
    pub fn for_publication(&mut self, result: ResultId) -> ResultId {
        let data = self.get(result);
        if matches!(data.kind, Kind::Tuple | Kind::Frozenset) && !data.recursively_stable {
            return self.publish_dag(result, false, false);
        }
        self.publication_shallow(result)
    }

    /// `expression_result_for_owned_binding`.
    pub fn for_owned_binding(&mut self, result: ResultId) -> ResultId {
        if !self.get(result).fresh_container {
            return result;
        }
        let mut fields = self.fields_of(result);
        fields.fresh_container = false;
        self.make(fields)
    }

    /// `expression_result_without_mutable_contents`.
    pub fn without_mutable_contents(&mut self, result: ResultId, preserve_owner: bool) -> ResultId {
        self.publish_dag(result, preserve_owner, true)
    }

    /// `_publish_expression_result_dag`.
    fn publish_dag(
        &mut self,
        result: ResultId,
        preserve_owner: bool,
        expire_mutable_elements: bool,
    ) -> ResultId {
        let mut completed: HashMap<(ResultId, bool), ResultId> = HashMap::new();
        let mut published_results: HashMap<(ResultId, bool), ResultId> = HashMap::new();
        let mut pending = vec![(result, preserve_owner, false)];
        while let Some((current, retain_outer, expanded)) = pending.pop() {
            let identity = (current, retain_outer);
            if completed.contains_key(&identity) {
                continue;
            }
            let published = match published_results.get(&identity) {
                Some(published) => *published,
                None => {
                    let mut published = if retain_outer {
                        self.for_owned_binding(current)
                    } else {
                        self.publication_shallow(current)
                    };
                    if expire_mutable_elements
                        && self.get(published).class_call_proofs & MUTABLE_CLASS_PROOFS != 0
                    {
                        let mut fields = self.fields_of(published);
                        fields.class_call_proofs &= !MUTABLE_CLASS_PROOFS;
                        published = self.make(fields);
                    }
                    published_results.insert(identity, published);
                    published
                }
            };
            let data = self.data(published);
            if data.recursively_stable {
                completed.insert(identity, published);
                continue;
            }
            let mut child = data.element;
            if data.kind.is_mutable() && !retain_outer {
                if !expire_mutable_elements {
                    completed.insert(identity, published);
                    continue;
                }
                child = child.map(|child| self.without_value_facts(child));
                if child == Some(self.unknown) {
                    child = None;
                }
                let done = if child == data.element {
                    published
                } else {
                    let mut fields = self.fields_of(published);
                    fields.element = child;
                    self.make(fields)
                };
                completed.insert(identity, done);
                continue;
            }
            let members = data.items.map(|items| self.item_list(items));
            let has_members = members.as_ref().is_some_and(|items| !items.is_empty());
            if !expanded && (child.is_some() || has_members) {
                pending.push((current, retain_outer, true));
                if let Some(child) = child {
                    pending.push((child, false, false));
                }
                if let Some(members) = &members {
                    pending.extend(members.iter().map(|item| (item.result, false, false)));
                }
                continue;
            }
            let child = child.map(|child| completed[&(child, false)]);
            let mut new_items = data.items;
            if let Some(members) = &members
                && members
                    .iter()
                    .any(|item| completed[&(item.result, false)] != item.result)
            {
                let rebuilt = members
                    .iter()
                    .map(|item| Item {
                        result: completed[&(item.result, false)],
                        expanded: item.expanded,
                    })
                    .collect();
                new_items = Some(self.intern_items(rebuilt));
            }
            let descendants_changed = child != data.element || new_items != data.items;
            let release_may_call = data.release_may_call
                || retain_outer
                    && descendants_changed
                    && (child.is_some_and(|child| self.get(child).release_may_call)
                        || new_items.is_some_and(|items| {
                            self.item_list(items)
                                .iter()
                                .any(|item| self.get(item.result).release_may_call)
                        }));
            let done = if !descendants_changed {
                published
            } else {
                let mut fields = self.fields_of(published);
                fields.items = new_items;
                fields.element = child;
                fields.release_may_call = release_may_call;
                fields.publication_release_stable = Some(if release_may_call {
                    false
                } else {
                    data.publication_release_stable
                });
                self.make(fields)
            };
            completed.insert(identity, done);
        }
        completed[&(result, preserve_owner)]
    }

    /// `_sequence_item_at`: select from compact ordered displays.
    fn sequence_item_at(&mut self, owner: ResultId, mut index: u64) -> Option<ResultId> {
        let mut current = owner;
        loop {
            let data = self.data(current);
            if let Some(value) = &data.value
                && matches!(data.kind, Kind::Str | Kind::Bytes)
            {
                let selected = match &value.0 {
                    Scalar::Str(text) => Scalar::Str(crate::PythonString::from_code_point(
                        text.code_points().nth(index as usize)?,
                    )),
                    Scalar::Bytes(bytes) => {
                        Scalar::Int(PyInt::Small(i64::from(*bytes.get(index as usize)?)))
                    }
                    _ => return None,
                };
                return Some(self.scalar(selected, false));
            }
            if !matches!(data.kind, Kind::Tuple | Kind::List) {
                return None;
            }
            let items = self.item_list(data.items?);
            let mut next = None;
            for member in items.iter() {
                let length = if member.expanded {
                    self.get(member.result).length?
                } else {
                    1
                };
                if index >= length {
                    index -= length;
                    continue;
                }
                if !member.expanded {
                    return Some(member.result);
                }
                next = Some(member.result);
                break;
            }
            current = next?;
        }
    }

    /// `static_subscription_shape`: `(result, invokes_python)`.
    pub fn subscription_shape(
        &mut self,
        owner: ResultId,
        index: ResultId,
        slice_parts: Option<[ResultId; 3]>,
        index_may_mutate: bool,
    ) -> (ResultId, bool) {
        let owner = if index_may_mutate {
            self.without_mutable_contents(owner, false)
        } else {
            owner
        };
        let owner_data = self.data(owner);
        let mut unknown = {
            let mut fields = self.fields();
            fields.exposes_module_globals = owner_data.exposes_module_globals;
            fields.source_origins = owner_data.exposed_source_origins;
            fields.deferred = owner_data.exposed_deferred;
            self.make(fields)
        };
        if owner_data.kind == Kind::Unknown {
            if slice_parts.is_some() {
                unknown = self.without_value_facts(owner);
            } else if owner_data.cut {
                unknown = owner;
            } else if let Some(element) = owner_data.element {
                unknown = self.with_owner_provenance(element, &owner_data, unknown);
            }
            return (unknown, true);
        }
        if owner_data.kind == Kind::Dict {
            return (unknown, true);
        }
        if !matches!(
            owner_data.kind,
            Kind::Tuple | Kind::List | Kind::Str | Kind::Bytes | Kind::Bytearray | Kind::Range
        ) {
            return (
                self.unknown,
                matches!(owner_data.kind, Kind::FileText | Kind::FileBytes),
            );
        }
        if let Some(parts) = slice_parts {
            let kinds: Vec<Kind> = parts.iter().map(|part| self.get(*part).kind).collect();
            if kinds
                .iter()
                .any(|kind| matches!(kind, Kind::Unknown | Kind::FileText | Kind::FileBytes))
            {
                return (self.without_value_facts(owner), true);
            }
            if kinds
                .iter()
                .any(|kind| !matches!(kind, Kind::NoneType | Kind::Bool | Kind::Int))
            {
                return (self.unknown, false);
            }
            if parts.iter().all(|part| self.get(*part).value.is_some()) {
                let bounds: Vec<Option<PyInt>> = parts
                    .iter()
                    .map(|part| match self.value(*part) {
                        Some(Scalar::Int(value)) => Some(value.clone()),
                        Some(Scalar::Bool(value)) => Some(PyInt::Small(i64::from(*value))),
                        _ => None,
                    })
                    .collect();
                if bounds[2].as_ref().is_some_and(PyInt::is_zero) {
                    return (self.unknown, false);
                }
                if let Some(value) = &owner_data.value
                    && matches!(owner_data.kind, Kind::Str | Kind::Bytes)
                {
                    let sliced = slice_scalar(&value.0, &bounds[0], &bounds[1], &bounds[2]);
                    return (self.scalar(sliced, true), false);
                }
            }
            let element = self.iterable_element(owner);
            let mut fields = self.fields();
            fields.kind = owner_data.kind;
            fields.identities = inert();
            fields.exposes_module_globals = owner_data.exposes_module_globals;
            fields.release_may_call = owner_data.release_may_call;
            fields.fresh_container = matches!(owner_data.kind, Kind::List | Kind::Bytearray);
            fields.element = element;
            return (self.make(fields), false);
        }
        let index_data = self.data(index);
        if matches!(
            index_data.kind,
            Kind::Unknown | Kind::FileText | Kind::FileBytes
        ) {
            if let Some(element) = self.iterable_element(owner) {
                unknown = self.with_owner_provenance(element, &owner_data, unknown);
            }
            return (unknown, true);
        }
        if !matches!(index_data.kind, Kind::Bool | Kind::Int) {
            return (self.unknown, false);
        }
        let mut selected = None;
        if let (Some(value), Some(length)) = (&index_data.value, owner_data.length) {
            let offset = match &value.0 {
                Scalar::Int(PyInt::Small(offset)) => Some(*offset as i128),
                Scalar::Bool(value) => Some(i128::from(*value)),
                _ => None,
            };
            let offset = offset.map(|offset| {
                if offset < 0 {
                    offset + length as i128
                } else {
                    offset
                }
            });
            match offset {
                Some(offset) if (0..length as i128).contains(&offset) => {
                    selected = self.sequence_item_at(owner, offset as u64);
                }
                _ => return (self.unknown, false),
            }
        }
        if selected.is_none() {
            selected = self.iterable_element(owner);
        }
        match selected {
            Some(selected) => {
                let published = self.for_publication(selected);
                (self.with_evaluation(published, true), false)
            }
            None => (unknown, false),
        }
    }

    /// `replace(without_value_facts(element), exposes_module_globals=...,
    /// source_origins=owner.exposed | unknown.source_origins, deferred=...)`.
    fn with_owner_provenance(
        &mut self,
        element: ResultId,
        owner: &ResultData,
        unknown: ResultId,
    ) -> ResultId {
        let expired = self.without_value_facts(element);
        let unknown_data = self.data(unknown);
        let mut fields = self.fields_of(expired);
        fields.exposes_module_globals = owner.exposes_module_globals;
        fields.source_origins =
            self.union_keys(owner.exposed_source_origins, unknown_data.source_origins);
        fields.deferred = self.union_deferred(owner.exposed_deferred, unknown_data.deferred);
        self.make(fields)
    }

    /// `static_unpack_results`.
    pub fn unpack(
        &mut self,
        owner: ResultId,
        target_count: usize,
        starred_index: Option<usize>,
    ) -> Option<Vec<ResultId>> {
        let data = self.data(owner);
        if data.kind == Kind::Unknown
            && let Some(element) = data.element.or(data.cut.then_some(owner))
        {
            let element = self.without_value_facts(element);
            let starred = {
                let mut fields = self.fields();
                fields.element = Some(element);
                self.make(fields)
            };
            return Some(
                (0..target_count)
                    .map(|position| {
                        if Some(position) == starred_index {
                            starred
                        } else {
                            element
                        }
                    })
                    .collect(),
            );
        }
        if !matches!(
            data.kind,
            Kind::Tuple
                | Kind::List
                | Kind::Str
                | Kind::Bytes
                | Kind::Bytearray
                | Kind::Range
                | Kind::Set
                | Kind::Frozenset
                | Kind::Dict
        ) {
            return None;
        }
        let element = self.iterable_element(owner);
        let mut selected = Vec::with_capacity(target_count);
        for position in 0..target_count {
            if Some(position) == starred_index {
                let length = data
                    .length
                    .map(|length| length.saturating_sub(target_count as u64 - 1));
                let mut fields = self.fields();
                fields.kind = Kind::List;
                fields.identities = inert();
                fields.fresh_container = true;
                fields.length = length;
                fields.truth = length.map(|length| length != 0);
                fields.element = element;
                fields.exposes_module_globals = data.exposes_module_globals;
                selected.push(self.make(fields));
                continue;
            }
            let result = if matches!(data.kind, Kind::Set | Kind::Frozenset | Kind::Dict) {
                element.unwrap_or(self.unknown)
            } else {
                let offset = match starred_index {
                    Some(starred) if position > starred => position as i64 - target_count as i64,
                    _ => position as i64,
                };
                let index = self.scalar(Scalar::Int(PyInt::Small(offset)), false);
                self.subscription_shape(owner, index, None, false).0
            };
            selected.push(self.for_publication(result));
        }
        Some(selected)
    }

    /// `static_comparison_result`.
    pub fn comparison(&mut self, left: ResultId, operator: CmpOp, right: ResultId) -> ResultId {
        let truth = self.comparison_truth(left, operator, right);
        let required = self.get(left).evaluation_required || self.get(right).evaluation_required;
        if let Some(truth) = truth {
            return self.scalar(Scalar::Bool(truth), required);
        }
        match operator {
            CmpOp::Is | CmpOp::IsNot => {
                let mut fields = self.fields();
                fields.identities = inert();
                fields.kind = Kind::Bool;
                fields.evaluation_required = required;
                self.make(fields)
            }
            CmpOp::In | CmpOp::NotIn => {
                let mut fields = self.fields();
                fields.identities = inert();
                fields.kind = Kind::Bool;
                self.make(fields)
            }
            _ => self.unknown,
        }
    }

    /// `_comparison_truth`.
    fn comparison_truth(
        &mut self,
        left: ResultId,
        operator: CmpOp,
        right: ResultId,
    ) -> Option<bool> {
        let (l, r) = (self.data(left), self.data(right));
        match operator {
            CmpOp::Is | CmpOp::IsNot => {
                let (lv, rv) = (l.value.as_ref()?, r.value.as_ref()?);
                if !(matches!(l.kind, Kind::Bool | Kind::NoneType)
                    || matches!(r.kind, Kind::Bool | Kind::NoneType))
                {
                    return None;
                }
                let same = l.kind == r.kind && lv.0.py_eq(&rv.0);
                Some(if operator == CmpOp::Is { same } else { !same })
            }
            CmpOp::Eq | CmpOp::NotEq => {
                let container = |kind: Kind| {
                    matches!(
                        kind,
                        Kind::Bytearray
                            | Kind::Tuple
                            | Kind::List
                            | Kind::Set
                            | Kind::Frozenset
                            | Kind::Dict
                            | Kind::Range
                    )
                };
                let equal = match (&l.value, &r.value) {
                    (Some(lv), Some(rv)) => lv.0.py_eq(&rv.0),
                    _ if container(l.kind) && r.kind == Kind::Bool
                        || container(r.kind) && l.kind == Kind::Bool =>
                    {
                        false
                    }
                    _ => return None,
                };
                Some(if operator == CmpOp::Eq { equal } else { !equal })
            }
            CmpOp::Lt | CmpOp::LtE | CmpOp::Gt | CmpOp::GtE => {
                let (lv, rv) = (&l.value.as_ref()?.0, &r.value.as_ref()?.0);
                let comparable = matches!(lv, Scalar::Bool(_) | Scalar::Int(_) | Scalar::Float(_))
                    && matches!(rv, Scalar::Bool(_) | Scalar::Int(_) | Scalar::Float(_))
                    || matches!(
                        (lv, rv),
                        (Scalar::Str(_), Scalar::Str(_)) | (Scalar::Bytes(_), Scalar::Bytes(_))
                    );
                if !comparable {
                    return None;
                }
                let ordering = lv.py_cmp(rv);
                Some(match operator {
                    CmpOp::Lt => ordering.is_some_and(|o| o.is_lt()),
                    CmpOp::LtE => ordering.is_some_and(|o| o.is_le()),
                    CmpOp::Gt => ordering.is_some_and(|o| o.is_gt()),
                    _ => ordering.is_some_and(|o| o.is_ge()),
                })
            }
            CmpOp::In | CmpOp::NotIn => {
                let lv = l.value.as_ref()?.0.clone();
                let present = if let Some(items) = r.items {
                    if lv.has_nan() {
                        return None;
                    }
                    let mut pending: Vec<Item> =
                        self.item_list(items).iter().rev().copied().collect();
                    let mut expanded_seen: Vec<ResultId> = Vec::new();
                    let mut present = false;
                    while let Some(member) = pending.pop() {
                        let data = self.data(member.result);
                        if member.expanded {
                            if expanded_seen.contains(&member.result) {
                                continue;
                            }
                            expanded_seen.push(member.result);
                            let members = self.item_list(data.items?);
                            pending.extend(members.iter().rev().copied());
                        } else if let Some(value) = &data.value {
                            if value.0.has_nan() {
                                return None;
                            }
                            present |= lv.py_eq(&value.0);
                        } else {
                            return None;
                        }
                    }
                    present
                } else if l.kind == r.kind && matches!(l.kind, Kind::Str | Kind::Bytes) {
                    match (&lv, &r.value.as_ref()?.0) {
                        (Scalar::Str(needle), Scalar::Str(haystack)) => haystack.contains(needle),
                        (Scalar::Bytes(needle), Scalar::Bytes(haystack)) => {
                            contains_bytes(haystack, needle)
                        }
                        _ => return None,
                    }
                } else {
                    return None;
                };
                Some(if operator == CmpOp::In {
                    present
                } else {
                    !present
                })
            }
        }
    }

    /// `static_expression_result`: project a result without executing user
    /// code or inventing binding facts. A supplied fact is authoritative.
    pub fn expression<'f>(
        &mut self,
        tree: &Tree,
        expr: NodeId,
        mut facts: Option<&mut (dyn FactLookup + 'f)>,
    ) -> ResultId {
        macro_rules! child {
            ($node:expr) => {{
                let node: NodeId = $node;
                let fact = match facts.as_deref_mut() {
                    Some(lookup) => lookup.fact(self, node),
                    None => None,
                };
                match fact {
                    Some(fact) => fact,
                    None => self.expression(tree, node, facts.as_deref_mut()),
                }
            }};
        }
        macro_rules! recorded {
            () => {
                if let Some(lookup) = facts.as_deref_mut()
                    && let Some(fact) = lookup.fact(self, expr)
                {
                    return fact;
                }
            };
        }
        match tree.node(expr) {
            Node::Constant { value } => match value.scalar() {
                Some(value) => self.scalar(value, false),
                None => self.unknown,
            },
            Node::Call {
                func,
                args,
                keywords,
            } => {
                recorded!();
                if let Node::Attribute {
                    value: owner, attr, ..
                } = tree.node(*func)
                    && &**attr == "startswith"
                    && args.len() == 1
                    && keywords.is_empty()
                {
                    let (owner, prefix) = (*owner, args[0]);
                    let owner = child!(owner);
                    let prefix = child!(prefix);
                    if let Some(result) = self.starts_with(owner, prefix) {
                        return result;
                    }
                }
                self.unknown
            }
            Node::BinOp { left, op, right } => {
                let (left, op, right) = (*left, *op, *right);
                let left = child!(left);
                let right = child!(right);
                self.binary(left, op, right)
            }
            Node::NamedExpr { value, .. } => {
                let value = child!(*value);
                let mut fields = self.fields_of(value);
                fields.evaluation_required = true;
                fields.fresh_container = false;
                self.make(fields)
            }
            Node::Subscript { value, slice, .. } => {
                recorded!();
                let (value, slice) = (*value, *slice);
                let index_parts: Vec<Option<NodeId>> = match tree.node(slice) {
                    Node::Slice { lower, upper, step } => vec![*lower, *upper, *step],
                    _ => vec![Some(slice)],
                };
                let owner = child!(value);
                let index = child!(slice);
                let mut index_may_mutate = false;
                for part in index_parts.iter().flatten() {
                    let part = child!(*part);
                    if self.get(part).evaluation_required {
                        index_may_mutate = true;
                        break;
                    }
                }
                let slice_parts = if let Node::Slice { lower, upper, step } = tree.node(slice) {
                    let mut parts = [self.unknown; 3];
                    for (slot, part) in parts.iter_mut().zip([*lower, *upper, *step]) {
                        *slot = match part {
                            Some(part) => child!(part),
                            None => self.scalar(Scalar::None, false),
                        };
                    }
                    Some(parts)
                } else {
                    None
                };
                self.subscription_shape(owner, index, slice_parts, index_may_mutate)
                    .0
            }
            Node::Name { .. } | Node::Attribute { .. } => match facts.as_deref_mut() {
                Some(lookup) => lookup.fact(self, expr).unwrap_or(self.unknown),
                None => self.unknown,
            },
            Node::Tuple { elts, .. } | Node::List { elts, .. } | Node::Set { elts } => {
                let kind = match tree.node(expr) {
                    Node::Tuple { .. } => Kind::Tuple,
                    Node::List { .. } => Kind::List,
                    _ => Kind::Set,
                };
                let elts = elts.clone();
                let mut display = Display::default();
                for element in elts {
                    if let Node::Starred { value, .. } = tree.node(element) {
                        let expansion = child!(*value);
                        display.expansion(self, expansion, true);
                    } else {
                        let result = child!(element);
                        display.member(self, result, true);
                    }
                }
                self.display(kind, display)
            }
            Node::Dict { keys, values } => {
                let (keys, values) = (keys.clone(), values.clone());
                let mut display = Display::default();
                for (key, value) in keys.into_iter().zip(values) {
                    let value_result = child!(value);
                    display.value(self, value_result);
                    match key {
                        Some(key) => {
                            let key_result = child!(key);
                            display.member(self, key_result, false);
                        }
                        None => {
                            let expansion = child!(value);
                            display.dict_expansion(self, expansion);
                        }
                    }
                }
                self.display(Kind::Dict, display)
            }
            Node::GeneratorExp { elt, .. } => {
                let elt = child!(*elt);
                let data = self.data(elt);
                let mut fields = self.fields();
                fields.exposes_module_globals = data.exposes_module_globals;
                fields.source_origins = data.source_origins;
                fields.exposed_source_origins = data.exposed_source_origins;
                fields.deferred = data.deferred;
                fields.exposed_deferred = data.exposed_deferred;
                let yielded = self.make(fields);
                let yielded_data = self.data(yielded);
                if yielded_data.exposes_module_globals
                    || !self.deferred_set(yielded_data.exposed_deferred).is_empty()
                    || !self.keys(yielded_data.exposed_source_origins).is_empty()
                {
                    let mut fields = self.fields();
                    fields.element = Some(yielded);
                    self.make(fields)
                } else {
                    self.unknown
                }
            }
            Node::ListComp { elt, .. } | Node::SetComp { elt, .. } => {
                let kind = if matches!(tree.node(expr), Node::ListComp { .. }) {
                    Kind::List
                } else {
                    Kind::Set
                };
                let element = child!(*elt);
                self.comprehension(kind, None, element)
            }
            Node::DictComp { key, value, .. } => {
                let (key, value) = (*key, *value);
                let value = value.map(|value| child!(value));
                let element = child!(key);
                self.comprehension(Kind::Dict, value, element)
            }
            Node::UnaryOp { op, operand } => {
                let op = *op;
                let operand = child!(*operand);
                self.unary(op, operand)
            }
            Node::BoolOp { op, values } => {
                let (op, values) = (*op, values.clone());
                let mut exits = Vec::new();
                let mut required = false;
                for (index, value) in values.iter().enumerate() {
                    let result = child!(*value);
                    let data = self.data(result);
                    required |= data.evaluation_required;
                    let stops = index == values.len() - 1 || data.truth == Some(op == BoolOp::Or);
                    if stops || data.truth.is_none() {
                        exits.push(result);
                    }
                    if stops {
                        break;
                    }
                }
                if exits.is_empty() {
                    return self.unknown;
                }
                let joined = self.join(&exits);
                self.with_evaluation(joined, required)
            }
            Node::IfExp { test, body, orelse } => {
                let (test, body, orelse) = (*test, *body, *orelse);
                let test = child!(test);
                let test_data = self.data(test);
                let selected = match test_data.truth {
                    Some(truth) => child!(if truth { body } else { orelse }),
                    None => {
                        let body = child!(body);
                        let orelse = child!(orelse);
                        self.join(&[body, orelse])
                    }
                };
                let required =
                    test_data.evaluation_required || self.get(selected).evaluation_required;
                self.with_evaluation(selected, required)
            }
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let (left, ops, comparators) = (*left, ops.clone(), comparators.clone());
                let mut left = child!(left);
                let mut required = self.get(left).evaluation_required;
                let mut unknown = false;
                for (operator, comparator) in ops.into_iter().zip(comparators) {
                    let right = child!(comparator);
                    let comparison = self.comparison(left, operator, right);
                    let data = self.data(comparison);
                    required |= data.evaluation_required;
                    match data.truth {
                        Some(false) => {
                            if unknown {
                                return self.unknown;
                            }
                            return self.scalar(Scalar::Bool(false), required);
                        }
                        Some(true) => {}
                        None => {
                            unknown = true;
                            required = true;
                        }
                    }
                    left = right;
                }
                if unknown {
                    self.unknown
                } else {
                    self.scalar(Scalar::Bool(true), required)
                }
            }
            _ => self.unknown,
        }
    }

    fn comprehension(
        &mut self,
        kind: Kind,
        value: Option<ResultId>,
        element: ResultId,
    ) -> ResultId {
        let value = value.map(|value| self.data(value));
        let mut fields = self.fields();
        fields.kind = kind;
        fields.identities = inert();
        if let Some(value) = value {
            fields.exposes_module_globals = value.exposes_module_globals;
            fields.exposed_source_origins = value.exposed_source_origins;
            fields.exposed_deferred = value.exposed_deferred;
        }
        fields.evaluation_required = true;
        fields.release_may_call = true;
        fields.fresh_container = true;
        fields.element = Some(element);
        self.make(fields)
    }

    fn unary(&mut self, op: UnaryOp, operand: ResultId) -> ResultId {
        let data = self.data(operand);
        if op == UnaryOp::Not {
            return match data.truth {
                None => {
                    let mut fields = self.fields();
                    fields.identities = inert();
                    fields.kind = Kind::Bool;
                    self.make(fields)
                }
                Some(truth) => self.scalar(Scalar::Bool(!truth), data.evaluation_required),
            };
        }
        let mut numeric = KindSet::EMPTY;
        for kind in [Kind::Bool, Kind::Int, Kind::Float, Kind::Complex] {
            numeric.insert(kind);
        }
        let supported = match op {
            UnaryOp::UAdd | UnaryOp::USub => data.scalar_kinds.intersection(numeric),
            UnaryOp::Invert => data.scalar_kinds.intersection(KindSet::of(Kind::Int)),
            UnaryOp::Not => unreachable!("handled above"),
        };
        if !supported.is_empty()
            && let Some(value) = &data.value
        {
            if let Some(folded) = value.0.fold_unary(op) {
                return self.scalar(folded, data.evaluation_required);
            }
            if matches!(
                &value.0,
                Scalar::Bool(_) | Scalar::Int(_) | Scalar::Float(_) | Scalar::Complex(..)
            ) {
                return self.unknown;
            }
        }
        if supported.is_empty() {
            return self.unknown;
        }
        let mut kinds = KindSet::EMPTY;
        for kind in supported.iter() {
            kinds.insert(if kind == Kind::Bool { Kind::Int } else { kind });
        }
        let mut fields = self.fields();
        fields.scalar_kinds = kinds;
        fields.identities = inert();
        fields.evaluation_required = true;
        fields.release_may_call = false;
        self.make(fields)
    }

    /// A tuple or list of exactly these elements.
    pub fn sequence(&mut self, kind: Kind, elements: &[ResultId]) -> ResultId {
        let mut display = Display::default();
        display.start();
        for &element in elements {
            display.member(self, element, true);
        }
        self.display(kind, display)
    }

    fn display(&mut self, kind: Kind, display: Display) -> ResultId {
        let truth = if display.nonempty {
            Some(true)
        } else if display.uncertain {
            None
        } else {
            Some(false)
        };
        let length = if matches!(kind, Kind::Tuple | Kind::List) && display.ordered_length_known {
            Some(display.ordered_length)
        } else if truth == Some(false) {
            Some(0)
        } else {
            None
        };
        let element = self.sequence_element(&display.members);
        let items = (!display.uncertain).then(|| self.intern_items(display.members));
        let mut fields = self.fields();
        fields.truth = truth;
        fields.kind = kind;
        fields.identities = inert();
        fields.exposes_module_globals = display.exposes_module_globals;
        fields.exposed_source_origins = self.intern_keys(display.exposed_source_origins);
        fields.exposed_deferred = self.intern_deferred(display.exposed_deferred);
        fields.evaluation_required = true;
        fields.items = items;
        fields.release_may_call = display.release_may_call;
        fields.fresh_container = true;
        fields.length = length;
        fields.element = element;
        self.make(fields)
    }
}

/// The accumulators of a display (`Tuple`, `List`, `Set`, `Dict`).
#[derive(Default)]
struct Display {
    members: Vec<Item>,
    uncertain: bool,
    nonempty: bool,
    release_may_call: bool,
    exposes_module_globals: bool,
    exposed_source_origins: Vec<crate::tree::SourceKey>,
    exposed_deferred: Vec<super::result::Deferred>,
    ordered_length: u64,
    ordered_length_known: bool,
    started: bool,
}

impl Display {
    fn start(&mut self) {
        if !self.started {
            self.started = true;
            self.ordered_length_known = true;
        }
    }

    /// A plain element (`counts` for tuple/list/set elements) or a dict key.
    fn member(&mut self, results: &Results, result: ResultId, counts: bool) {
        self.start();
        let data = results.get(result);
        self.release_may_call |= data.release_may_call;
        self.exposes_module_globals |= data.exposes_module_globals;
        self.members.push(Item {
            result,
            expanded: false,
        });
        self.nonempty = true;
        if counts {
            self.ordered_length += 1;
        }
    }

    /// A dict value: it adds release and exposure, never membership.
    fn value(&mut self, results: &Results, result: ResultId) {
        self.start();
        let data = results.get(result);
        self.release_may_call |= data.release_may_call;
        self.exposes_module_globals |= data.exposes_module_globals;
        self.exposed_source_origins
            .extend_from_slice(results.keys(data.exposed_source_origins));
        self.exposed_deferred
            .extend_from_slice(results.deferred_set(data.exposed_deferred));
    }

    fn dict_expansion(&mut self, results: &Results, expansion: ResultId) {
        self.start();
        let data = results.get(expansion);
        self.members.push(Item {
            result: expansion,
            expanded: true,
        });
        if data.kind != Kind::Dict || data.items.is_none() {
            self.uncertain = true;
        } else {
            self.nonempty |= data.truth == Some(true);
        }
    }

    /// A starred element of a tuple, list or set display.
    fn expansion(&mut self, results: &Results, expansion: ResultId, _ordered: bool) {
        self.start();
        let data = results.get(expansion);
        self.release_may_call |= data.release_may_call;
        self.exposes_module_globals |= data.exposes_module_globals;
        self.members.push(Item {
            result: expansion,
            expanded: true,
        });
        if data.items.is_some() {
            self.nonempty |= data.truth == Some(true);
        } else if let Some(value) = &data.value
            && matches!(data.kind, Kind::Str | Kind::Bytes)
        {
            let nonempty = value.0.truth();
            self.nonempty |= nonempty;
            self.uncertain |= nonempty;
        } else {
            self.uncertain = true;
        }
        match data.length {
            None => self.ordered_length_known = false,
            Some(length) => self.ordered_length += length,
        }
    }
}

/// `_scalar_binary_result_kinds`: normal-result transfer only.
fn scalar_binary_kinds(
    left: &ResultData,
    operator: Operator,
    right: &ResultData,
    left_kind: Kind,
    right_kind: Kind,
) -> KindSet {
    let integer = |kind: Kind| matches!(kind, Kind::Bool | Kind::Int);
    let numeric = |kind: Kind| integer(kind) || matches!(kind, Kind::Float | Kind::Complex);
    let one = KindSet::of;
    if numeric(left_kind) && numeric(right_kind) {
        let promoted = if left_kind == Kind::Complex || right_kind == Kind::Complex {
            Kind::Complex
        } else if left_kind == Kind::Float || right_kind == Kind::Float {
            Kind::Float
        } else {
            Kind::Int
        };
        match operator {
            Operator::Add | Operator::Sub | Operator::Mult => return one(promoted),
            Operator::Div => {
                return one(if promoted == Kind::Complex {
                    Kind::Complex
                } else {
                    Kind::Float
                });
            }
            Operator::FloorDiv | Operator::Mod => {
                return if promoted == Kind::Complex {
                    KindSet::EMPTY
                } else {
                    one(promoted)
                };
            }
            Operator::Pow => {
                if promoted == Kind::Complex {
                    return one(Kind::Complex);
                }
                if integer(right_kind) {
                    if left_kind == Kind::Float {
                        return one(Kind::Float);
                    }
                    if let Some(value) = &right.value {
                        return one(if non_negative(&value.0) {
                            Kind::Int
                        } else {
                            Kind::Float
                        });
                    }
                    return one(Kind::Int).union(one(Kind::Float));
                }
                if let Some(value) = &left.value
                    && non_negative(&value.0)
                {
                    return one(Kind::Float);
                }
                return one(Kind::Float).union(one(Kind::Complex));
            }
            _ => {}
        }
        if integer(left_kind) && integer(right_kind) {
            match operator {
                Operator::BitAnd | Operator::BitOr | Operator::BitXor => {
                    return one(if left_kind == Kind::Bool && right_kind == Kind::Bool {
                        Kind::Bool
                    } else {
                        Kind::Int
                    });
                }
                Operator::LShift | Operator::RShift => return one(Kind::Int),
                _ => {}
            }
        }
    }
    let text = |kind: Kind| matches!(kind, Kind::Str | Kind::Bytes);
    if operator == Operator::Add && left_kind == right_kind && text(left_kind) {
        return one(left_kind);
    }
    if operator == Operator::Mult {
        if text(left_kind) && integer(right_kind) {
            return one(left_kind);
        }
        if text(right_kind) && integer(left_kind) {
            return one(right_kind);
        }
    }
    if operator == Operator::Mod && text(left_kind) {
        return one(left_kind);
    }
    KindSet::EMPTY
}

/// `value >= 0` for a known `bool`, `int` or `float`.
fn non_negative(value: &Scalar) -> bool {
    match value {
        Scalar::Bool(_) => true,
        Scalar::Int(value) => !value.is_negative(),
        Scalar::Float(value) => *value >= 0.0,
        _ => false,
    }
}

fn integer(value: &Scalar) -> Option<PyInt> {
    match value {
        Scalar::Bool(value) => Some(PyInt::Small(i64::from(*value))),
        Scalar::Int(value) => Some(value.clone()),
        _ => None,
    }
}

/// `_same_scalar_value`: exact merge identity that declines NaN merges.
fn same_scalar_value(left: &Scalar, right: &Scalar) -> bool {
    !(left.has_nan() || right.has_nan()) && left.same_literal(right)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// `value[slice(start, stop, step)]` for a `str` (by code point) or `bytes`.
fn slice_scalar(
    value: &Scalar,
    start: &Option<PyInt>,
    stop: &Option<PyInt>,
    step: &Option<PyInt>,
) -> Scalar {
    match value {
        Scalar::Str(text) => {
            let points: Vec<u32> = text.code_points().collect();
            let mut result = crate::PythonString::new();
            for index in slice_indices(points.len(), start, stop, step) {
                result.push_code_point(points[index]);
            }
            Scalar::Str(result)
        }
        Scalar::Bytes(bytes) => Scalar::Bytes(
            slice_indices(bytes.len(), start, stop, step)
                .map(|i| bytes[i])
                .collect::<Vec<u8>>()
                .into(),
        ),
        _ => unreachable!("only str and bytes slices fold"),
    }
}

/// CPython's `PySlice_AdjustIndices` over a sequence of `length` items.
fn slice_indices(
    length: usize,
    start: &Option<PyInt>,
    stop: &Option<PyInt>,
    step: &Option<PyInt>,
) -> impl Iterator<Item = usize> {
    let length = length as i128;
    let clamp = |value: &PyInt| -> i128 {
        match value.as_i64() {
            Some(value) => i128::from(value),
            None if value.is_negative() => i128::MIN / 4,
            None => i128::MAX / 4,
        }
    };
    let step = step.as_ref().map_or(1, clamp);
    let adjust = |value: Option<&PyInt>, default: i128, low: i128, high: i128| -> i128 {
        match value {
            None => default,
            Some(value) => {
                let mut value = clamp(value);
                if value < 0 {
                    value += length;
                    if value < low {
                        value = low;
                    }
                } else if value > high {
                    value = high;
                }
                value
            }
        }
    };
    let (start, stop) = if step > 0 {
        (
            adjust(start.as_ref(), 0, 0, length),
            adjust(stop.as_ref(), length, 0, length),
        )
    } else {
        (
            adjust(start.as_ref(), length - 1, -1, length - 1),
            adjust(stop.as_ref(), -1, -1, length - 1),
        )
    };
    let mut index = start;
    std::iter::from_fn(move || {
        let live = if step > 0 { index < stop } else { index > stop };
        if !live {
            return None;
        }
        let current = index;
        index += step;
        Some(current as usize)
    })
}
