//! Positive callable producers and their consumers for one reached program.
//! Registrations can precede a declaration, an actual or a returned value.
use super::ModuleId;
use super::demand::OpenDemand;
use crate::SourceKey;
use crate::closed_world::incidences::Incidences;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) type Callable = (ModuleId, SourceKey);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Value {
    Source(ModuleId, SourceKey),
    Callee(usize),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Use {
    Forward(Value),
    Invoke(usize),
    Demand(OpenDemand),
}
#[derive(Default)]
pub(super) struct CallableFlow {
    values: HashMap<Value, Incidences<Callable, Use>>,
    queue: VecDeque<Value>,
    queued: HashSet<Value>,
}
impl CallableFlow {
    pub(super) fn publish(&mut self, value: Value, origin: Callable) {
        if self.values.entry(value).or_default().publish(origin) && self.queued.insert(value) {
            self.queue.push_back(value);
        }
    }
    pub(super) fn register(&mut self, value: Value, usage: Use) {
        if self.values.entry(value).or_default().demand(usage) && self.queued.insert(value) {
            self.queue.push_back(value);
        }
    }
    pub(super) fn drain(&mut self, effects: &mut Vec<(Callable, Use)>) {
        let mut joined = Vec::new();
        while let Some(value) = self.queue.pop_front() {
            self.queued.remove(&value);
            self.values
                .get_mut(&value)
                .expect("queued value")
                .drain(|origin, usage| joined.push((*origin, *usage)));
            for (origin, usage) in joined.drain(..) {
                match usage {
                    Use::Forward(next) => self.publish(next, origin),
                    _ => effects.push((origin, usage)),
                }
            }
        }
    }
}
