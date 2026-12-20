//! Positive callable producers and their consumers for one reached program.
//! Registrations can precede a declaration, an actual or a returned value.
use super::ModuleId;
use super::demand::{MappingOwner, OpenDemand};
use crate::SourceKey;
use crate::closed_world::incidences::Incidences;
use molt_python_identity::PythonIdentity;
use std::collections::{HashMap, HashSet, VecDeque};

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
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Value {
    Source(ModuleId, SourceKey),
    Returned(Callable),
    Callee(usize),
    /// The member a call dispatched by name selects on an instance: the
    /// instance binds the member's first parameter.
    Bound(usize),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Use {
    Forward(Value),
    InstanceLoss(SourceKey),
    Invoke(usize),
    /// Invoke at a site with the receiver bound to the first parameter.
    InvokeBound(usize),
    Demand(OpenDemand),
    /// Select a member by name (`SourceDemands::selects`) on each origin.
    Select(usize),
    /// A live class inherits from each origin.
    Base,
    /// A `getattr` with an unproved name may select each origin's builtins
    /// environment into the element source.
    BuiltinsEnvironment(ModuleId, SourceKey),
}
#[derive(Default)]
pub(super) struct CallableFlow {
    values: HashMap<Value, Incidences<Origin, Use>>,
    queue: VecDeque<Value>,
    queued: HashSet<Value>,
}
impl CallableFlow {
    pub(super) fn publish(&mut self, value: Value, origin: Callable) {
        self.produce(value, Origin::Callable(origin));
    }

    pub(super) fn produce(&mut self, value: Value, origin: Origin) {
        if self.values.entry(value).or_default().publish(origin) && self.queued.insert(value) {
            self.queue.push_back(value);
        }
    }
    pub(super) fn register(&mut self, value: Value, usage: Use) {
        if self.values.entry(value).or_default().demand(usage) && self.queued.insert(value) {
            self.queue.push_back(value);
        }
    }
    /// A callable instance may also occupy the callee slot.
    pub(super) fn sole_callee(&self, site: usize, target: Callable) -> bool {
        self.values
            .get(&Value::Callee(site))
            .is_some_and(|row| row.candidates().copied().eq([Origin::Callable(target)]))
    }

    pub(super) fn instances(&self, value: Value) -> impl Iterator<Item = Callable> + '_ {
        self.values
            .get(&value)
            .into_iter()
            .flat_map(Incidences::candidates)
            .filter_map(|origin| match origin {
                Origin::Instance(key) => Some(*key),
                Origin::Callable(_)
                | Origin::BoundMethod(_)
                | Origin::Mapping(..)
                | Origin::Runtime(_)
                | Origin::Import(_) => None,
            })
    }

    pub(super) fn mappings(
        &self,
        value: Value,
    ) -> impl Iterator<Item = (MappingOwner, ModuleId, SourceKey)> + '_ {
        self.values
            .get(&value)
            .into_iter()
            .flat_map(Incidences::candidates)
            .filter_map(|origin| match *origin {
                Origin::Mapping(target, module, source) => Some((target, module, source)),
                Origin::Callable(_)
                | Origin::Instance(_)
                | Origin::BoundMethod(_)
                | Origin::Runtime(_)
                | Origin::Import(_) => None,
            })
    }

    /// The callable declarations published at a value so far.
    pub(super) fn origins(&self, value: Value) -> impl Iterator<Item = &Callable> {
        self.values
            .get(&value)
            .into_iter()
            .flat_map(Incidences::candidates)
            .filter_map(|origin| match origin {
                Origin::Callable(key) => Some(key),
                Origin::Instance(_)
                | Origin::BoundMethod(_)
                | Origin::Mapping(..)
                | Origin::Runtime(_)
                | Origin::Import(_) => None,
            })
    }

    pub(super) fn drain(&mut self, effects: &mut Vec<(Origin, Use)>) {
        let mut joined = Vec::new();
        while let Some(value) = self.queue.pop_front() {
            self.queued.remove(&value);
            self.values
                .get_mut(&value)
                .expect("queued value")
                .drain(|origin, usage| joined.push((*origin, *usage)));
            for (origin, usage) in joined.drain(..) {
                match usage {
                    Use::Forward(next) => self.produce(next, origin),
                    Use::InstanceLoss(_) if !matches!(origin, Origin::Instance(_)) => {}
                    _ => effects.push((origin, usage)),
                }
            }
        }
    }
}
