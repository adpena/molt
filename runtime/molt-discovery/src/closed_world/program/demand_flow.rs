//! Positive callable producers and their consumers for one reached program.
//! Registrations can precede a declaration, an actual or a returned value.
use super::ModuleId;
use super::demand::{MappingOwner, MemberDispatch, OpenDemand};
use crate::SourceKey;
use crate::closed_world::incidences::{Incidences, OriginId};
use indexmap::{IndexMap, IndexSet};
use molt_python_identity::PythonIdentity;
use std::collections::VecDeque;

pub(super) type Callable = (ModuleId, SourceKey);

/// A class can be called. The instance it returns instead exposes its
/// initializer to writers. Both flow through the same slots and formals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Origin {
    Callable(Callable),
    Import(PythonIdentity),
    Runtime(molt_codegen_abi::RuntimeCallable),
    Instance(Callable),
    BoundMethod(Callable),
    /// Reflected dictionaries follow arguments without becoming callees.
    Mapping(MappingOwner, ModuleId, SourceKey),
    /// The namespace of an object that can hold runtime entries, or a value
    /// a program derives from it.
    Namespace(NamespaceView),
}
/// How far a program has read into an object's namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum NamespaceView {
    /// The mapping. A key selects an entry; iteration yields names only.
    Mapping,
    /// A bound method of the mapping or of its contents.
    Method,
    /// A bound method that selects one entry by key (`DictLookup`).
    Lookup,
    /// `x.__getattribute__`, which selects one member by its last argument.
    Getter,
    /// A view, an iterator, a pair or a copy with entries inside.
    Contents,
}

/// A reference travels through ordinary forward edges as one candidate.
/// Its members stay on the write row, including writes that arrive later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Contribution {
    Concrete(Origin),
    Registry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Value {
    Source(ModuleId, SourceKey),
    Registry(crate::symbol::Symbol),
    RegistryRead,
    RegistryWrite,
    RegistryReaders,
    RegistryProjection(crate::symbol::Symbol),
    Returned(Callable),
    Callee(usize),
    /// Only the incoming origins are common. Each invocation remains
    /// a distinct use, including its binding and site-local operands.
    Member(MemberDispatch),
    Bound(MemberDispatch),
    /// What subscribing this class calls: its `__class_getitem__`.
    ClassItem(Callable),
    /// Each class that takes part in a subclass check: the other class that
    /// a `__subclasscheck__` or `__subclasshook__` receives.
    CheckedClass,
    /// The members of a class that the runtime calls with no call site.
    Implied(Callable),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Use {
    Forward(Value),
    InstanceLoss(SourceKey),
    /// Invoke at a site whose callee value the flow proves.
    Invoke(usize),
    /// Invoke a name-dispatched candidate with the receiver bound to the
    /// first parameter.
    InvokeBound(usize),
    /// Invoke a name-dispatched candidate as itself (a descriptor or a
    /// class): the site's receiver does not prove it.
    Dispatch(usize),
    Demand(OpenDemand),
    /// Select a member by name (`SourceDemands::selects`) on each origin.
    Select(usize),
    /// Transfer a stored value to each resolved module field.
    Store(usize),
    /// Computed member or dictionary observation on this receiver.
    OpenMembers,
    /// Select a member by name on each class origin as on an instance of
    /// it: a class selecting a member of its metaclass.
    SelectInstance(usize),
    /// Search a base for the `__new__` that makes an instance of a class
    /// (`SourceDemands::creations`).
    CreateThrough(usize),
    /// Select a member by name on the metaclass of each class origin, which
    /// the class header or a base names.
    SelectMetaclass(usize),
    /// Select a member by name after each class origin in its MRO, as
    /// `super()` does (`SourceDemands::select_super`).
    SelectSuper(usize),
    /// A live class inherits from each origin.
    Base,
    /// A `getattr` with an unproved name may select each origin's builtins
    /// environment into the element source.
    BuiltinsEnvironment(ModuleId, SourceKey),
    /// Read an element (`SourceDemands::elements`) of a namespace.
    Element(usize),
    /// Copy the contents into a container the flow does not follow.
    Copied,
}
// All IDs are local to one solve. No slot is reused while a pending
// rectangle can refer to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RowId(u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct UseId(u32);

fn index(i: usize) -> u32 {
    u32::try_from(i).expect("discovery relation exceeds u32 address space")
}

#[derive(Default)]
struct Row {
    inputs: Incidences<UseId>,
    queued: bool,
}

#[derive(Default)]
pub(super) struct CallableFlow {
    values: IndexMap<Value, Row>,
    origins: IndexSet<Contribution>,
    registry: Option<OriginId>,
    uses: IndexSet<Use>,
    // Forward targets are resolved once, at edge insertion.
    forwards: Vec<Option<RowId>>,
    queue: VecDeque<RowId>,
    effects: VecDeque<Delivery>,
}

/// Consecutive origins sent to one terminal. The terminal is evaluated only
/// after all forwarding has closed, even across cycles and late registrations.
struct Delivery {
    row: RowId,
    usage: UseId,
    origins: std::ops::Range<u32>,
}

impl CallableFlow {
    fn row(&mut self, value: Value) -> RowId {
        let entry = self.values.entry(value);
        let id = RowId(index(entry.index()));
        entry.or_default();
        id
    }

    pub(super) fn publish(&mut self, value: Value, origin: Callable) {
        self.produce(value, Origin::Callable(origin));
    }

    pub(super) fn produce(&mut self, value: Value, origin: Origin) {
        let origin = OriginId(index(
            self.origins.insert_full(Contribution::Concrete(origin)).0,
        ));
        self.insert(value, origin);
    }

    pub(super) fn connect_registry(&mut self) {
        if self.registry.is_none() {
            let id = OriginId(index(self.origins.insert_full(Contribution::Registry).0));
            self.registry = Some(id);
            self.insert(Value::RegistryReaders, id);
        }
    }

    fn insert(&mut self, value: Value, origin: OriginId) {
        let id = self.row(value);
        let row = &mut self.values[id.0 as usize];
        if row.inputs.publish(origin) && !std::mem::replace(&mut row.queued, true) {
            self.queue.push_back(id);
        }
    }

    pub(super) fn register(&mut self, value: Value, usage: Use) {
        let id = self.row(value);
        let (i, inserted) = self.uses.insert_full(usage);
        if inserted {
            let target = if let Use::Forward(next) = usage {
                Some(self.row(next))
            } else {
                None
            };
            self.forwards.push(target);
        }
        let row = &mut self.values[id.0 as usize];
        if row.inputs.demand(UseId(index(i))) && !std::mem::replace(&mut row.queued, true) {
            self.queue.push_back(id);
        }
    }

    pub(super) fn candidates(&self, value: Value) -> impl Iterator<Item = &Origin> {
        let local = self.values.get(&value);
        let writes = local
            .filter(|row| {
                value != Value::RegistryWrite
                    && self.registry.is_some_and(|id| row.inputs.contains(id))
            })
            .and_then(|row| Some((row, self.values.get(&Value::RegistryWrite)?)));
        local
            .into_iter()
            .flat_map(|r| r.inputs.candidates())
            .chain(writes.into_iter().flat_map(|(row, writes)| {
                writes
                    .inputs
                    .candidates()
                    .filter(move |id| !row.inputs.contains(**id))
            }))
            .filter_map(|id| match &self.origins[id.0 as usize] {
                Contribution::Concrete(origin) => Some(origin),
                Contribution::Registry => None,
            })
    }
    /// A callable instance may also occupy the callee slot.
    pub(super) fn sole_callee(&self, callee: Value, target: Callable) -> bool {
        self.candidates(callee)
            .copied()
            .eq([Origin::Callable(target)])
    }

    pub(super) fn instances(&self, value: Value) -> impl Iterator<Item = Callable> + '_ {
        self.candidates(value).filter_map(|origin| match origin {
            Origin::Instance(key) => Some(*key),
            Origin::Callable(_)
            | Origin::BoundMethod(_)
            | Origin::Mapping(..)
            | Origin::Runtime(_)
            | Origin::Namespace(_)
            | Origin::Import(_) => None,
        })
    }

    pub(super) fn mappings(
        &self,
        value: Value,
    ) -> impl Iterator<Item = (MappingOwner, ModuleId, SourceKey)> + '_ {
        self.candidates(value).filter_map(|origin| match *origin {
            Origin::Mapping(target, module, source) => Some((target, module, source)),
            Origin::Callable(_)
            | Origin::Instance(_)
            | Origin::BoundMethod(_)
            | Origin::Runtime(_)
            | Origin::Namespace(_)
            | Origin::Import(_) => None,
        })
    }

    /// The callable declarations published at a value so far.
    pub(super) fn origins(&self, value: Value) -> impl Iterator<Item = &Callable> {
        self.candidates(value).filter_map(|origin| match origin {
            Origin::Callable(key) => Some(key),
            Origin::Instance(_)
            | Origin::BoundMethod(_)
            | Origin::Mapping(..)
            | Origin::Runtime(_)
            | Origin::Namespace(_)
            | Origin::Import(_) => None,
        })
    }

    /// Finish the forward closure before exposing a terminal to the caller.
    /// Effects can add either input; those arrivals start the next wave.
    pub(super) fn next_effect(&mut self) -> Option<(Contribution, Use)> {
        let mut runs = Vec::new();
        loop {
            while let Some(delivery) = self.effects.front_mut() {
                let Some(offset) = delivery.origins.next() else {
                    self.effects.pop_front();
                    continue;
                };
                let id = self.values[delivery.row.0 as usize]
                    .inputs
                    .candidate(offset as usize);
                let origin = self.origins[id.0 as usize];
                let usage = self.uses[delivery.usage.0 as usize];
                match origin {
                    // A read stored back into the registry closes a cycle. Only
                    // the concrete members of that row may leave it again.
                    Contribution::Registry
                        if self.values.get_index_of(&Value::RegistryWrite)
                            == Some(delivery.row.0 as usize) =>
                    {
                        continue;
                    }
                    Contribution::Concrete(o)
                        if match usage {
                            Use::InstanceLoss(_) => !matches!(o, Origin::Instance(_)),
                            Use::Element(_) | Use::Copied => !matches!(o, Origin::Namespace(_)),
                            _ => false,
                        } =>
                    {
                        continue;
                    }
                    _ => return Some((origin, usage)),
                }
            }
            if self.queue.is_empty() {
                return None;
            }
            while let Some(id) = self.queue.pop_front() {
                let row = &mut self.values[id.0 as usize];
                row.queued = false;
                for rect in row.inputs.take_delta() {
                    if rect.candidates.is_empty() {
                        continue;
                    }
                    runs.clear();
                    for d in rect.demands {
                        let usage = *self.values[id.0 as usize].inputs.usage(d);
                        if let Some(next) = self.forwards[usage.0 as usize] {
                            if next == id {
                                continue;
                            }
                            let [(_, source), (_, target)] = self
                                .values
                                .get_disjoint_indices_mut([id.0 as usize, next.0 as usize])
                                .expect("distinct registered flow rows");
                            if runs.is_empty() {
                                source.inputs.runs(rect.candidates.clone(), &mut runs);
                            }
                            if target.inputs.receive(&source.inputs, &runs)
                                && !std::mem::replace(&mut target.queued, true)
                            {
                                self.queue.push_back(next);
                            }
                        } else {
                            self.effects.push_back(Delivery {
                                row: id,
                                usage,
                                origins: index(rect.candidates.start)..index(rect.candidates.end),
                            });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceKind;

    #[test]
    fn cyclic_registry_reads_preserve_singleton_proofs_until_a_distinct_writer_arrives() {
        let key = SourceKey {
            line: 1,
            col: 0,
            end_line: 1,
            end_col: 1,
            kind: SourceKind::FunctionDef,
        };
        let a = (ModuleId(1), key);
        let b = (ModuleId(2), key);
        let local = Value::Source(ModuleId(3), key);
        let reader = Value::Source(ModuleId(4), key);
        for direct_first in [true, false] {
            let mut flow = CallableFlow::default();
            flow.register(Value::RegistryReaders, Use::Forward(reader));
            flow.register(reader, Use::Forward(Value::RegistryWrite));
            flow.register(local, Use::Forward(reader));
            if direct_first {
                flow.publish(local, a);
            }
            flow.connect_registry();
            assert_eq!(flow.next_effect(), None);
            if !direct_first {
                assert_eq!(flow.candidates(reader).count(), 0);
                flow.publish(local, a);
            }
            assert_eq!(flow.next_effect(), None);
            assert!(flow.sole_callee(reader, a));
            flow.publish(Value::RegistryWrite, b);
            assert!(!flow.sole_callee(reader, a));
            assert!(flow.sole_callee(local, a));
            assert!(flow.origins(reader).copied().eq([a, b]));
        }
    }
}
