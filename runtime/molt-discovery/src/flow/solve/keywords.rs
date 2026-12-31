//! Join dictionary fields with the keyword parameters that consume them.
//! Each run is immutable. Readers retain indices across new calls and writes.

use super::*;
use hashbrown::HashTable;
use std::hash::{BuildHasher, BuildHasherDefault};

/// Only mappings can forward keys. Explicit names shadow their own
/// call's mappings. Keep both runs together, with no per-call allocator.
#[derive(Clone, Copy)]
struct Forwarded {
    arguments: Run,
    start: u32,
    mappings: u32,
    end: u32,
}

#[derive(Clone, Copy)]
struct Projection {
    targets: Run,
    previous: u32,
}

#[derive(Default)]
pub(super) struct Forwarding {
    // Heads of the call and projection chains for each keyword pack.
    // None means no downstream reader has requested this pack yet.
    heads: IntMap<u32, (u32, Option<u32>)>,
    // A call's explicit spellings and mapping operands are independent
    // of the callee. Keep them once, then join each input to a pack once.
    inputs: IntMap<Run, u32>,
    calls: Vec<Forwarded>,
    attached: IntSet<(u32, u32)>,
    bindings: Vec<(u32, u32)>,
    projections: Vec<Projection>,
    operands: Vec<u32>,
    /// Sorted runs of (keyword, destination). The original ids remain
    /// valid even when copy cycles merge the destination values.
    targets: Vec<(u32, u32)>,
    /// The unknown-key source and its sorted destinations define a direct
    /// read. The directory references immutable ranges in the target column.
    direct: HashTable<(u32, Run)>,
    /// Declared parameters and already requested fields never need a
    /// second upstream projection. Both still admit stores to the pack.
    covered: IntSet<(u32, u32)>,
    /// An absent name has no value until its first store. Track exact
    /// readers separately so demand cannot inflate the dictionary.
    waiting: IntMap<(u32, u32), u32>,
    /// Exact stores to held fields with no reader yet. Equal sequences of
    /// source IDs share storage, never a mutable cell or a copy edge.
    deferred: IntMap<(u32, u32), u32>,
    sources: indexmap::IndexSet<(u32, u32), std::hash::BuildHasherDefault<crate::flow::IntHasher>>,
}

impl Forwarding {
    pub(super) fn bytes(&self) -> usize {
        self.heads.capacity() * (size_of::<(u32, (u32, Option<u32>))>() + 1)
            + self.inputs.capacity() * (size_of::<(Run, u32)>() + 1)
            + self.attached.capacity() * (size_of::<(u32, u32)>() + 1)
            + self.bindings.capacity() * size_of::<(u32, u32)>()
            + self.calls.capacity() * size_of::<Forwarded>()
            + self.projections.capacity() * size_of::<Projection>()
            + self.operands.capacity() * size_of::<u32>()
            + self.direct.capacity() * (size_of::<(u32, Run)>() + 1)
            + self.targets.capacity() * size_of::<(u32, u32)>()
            + self.covered.capacity() * (size_of::<(u32, u32)>() + 1)
            + (self.waiting.capacity() + self.deferred.capacity())
                * (size_of::<((u32, u32), u32)>() + 1)
            + self.sources.capacity() * (size_of::<(u32, u32)>() + 2 * size_of::<usize>() + 1)
    }

    fn offset(&self) -> u32 {
        u32::try_from(self.operands.len()).expect("too many forwarded operands")
    }

    fn target_end(&self) -> u32 {
        u32::try_from(self.targets.len()).expect("too many keyword destinations")
    }

    fn run(&self, start: u32) -> Run {
        Run {
            start,
            length: self.target_end() - start,
        }
    }

    /// The candidate is the unpublished tail. On a hit discard only
    /// that tail, keeping every previously published range stable.
    fn intern_direct(&mut self, rest: u32, candidate: Run) -> (Run, bool) {
        use hashbrown::hash_table::Entry;
        let rows = &self.targets;
        let hash = |&(source, run): &(u32, Run)| {
            BuildHasherDefault::<crate::flow::IntHasher>::default()
                .hash_one((source, &rows[run.range()]))
        };
        let key = (rest, candidate);
        let found = self.direct.entry(
            hash(&key),
            |&(source, run)| source == rest && rows[run.range()] == rows[candidate.range()],
            hash,
        );
        match found {
            Entry::Occupied(row) => {
                let previous = row.get().1;
                self.targets.truncate(candidate.start as usize);
                (previous, false)
            }
            Entry::Vacant(row) => {
                row.insert(key);
                (candidate, true)
            }
        }
    }

    fn input(&mut self, slots: &IntMap<u32, u32>, arguments: Run, rows: &[Argument]) -> u32 {
        if let Some(&id) = self.inputs.get(&arguments) {
            return id;
        }
        let start = self.offset();
        self.operands.extend(slots.keys().copied());
        self.operands[start as usize..].sort_unstable();
        let mappings = self.offset();
        self.operands.extend(
            rows.iter()
                .filter_map(|&(pass, value)| (pass == Pass::Mapping).then_some(value)),
        );
        let end = self.offset();
        let call = u32::try_from(self.calls.len()).expect("too many mapping calls");
        self.calls.push(Forwarded {
            arguments,
            start,
            mappings,
            end,
        });
        self.inputs.insert(arguments, call);
        call
    }

    /// The ordinary binding handles receiver, explicit arguments and
    /// protocol effects at every site. Forwarding depends only on the
    /// pack, the run's mapping operands and its explicit spellings.
    fn attach(&mut self, pack: u32, call: u32) -> Option<u32> {
        if !self.attached.insert((pack, call)) {
            return None;
        }
        let (head, projection) = self.heads.entry(pack).or_insert((NONE, None));
        let binding = u32::try_from(self.bindings.len())
            .ok()
            .filter(|&id| id != NONE)
            .expect("too many mapping bindings");
        self.bindings.push((call, *head));
        *head = binding;
        Some(projection.unwrap_or(NONE))
    }

    fn activate(&mut self, pack: u32, function: &extent::Function) {
        let (_, first) = self.heads.entry(pack).or_insert((NONE, None));
        if first.is_none() {
            self.covered.extend(
                function
                    .named_parameters()
                    .iter()
                    .map(|&(name, _)| (pack, name)),
            );
            *first = Some(NONE);
        }
    }

    fn observe(&mut self, pack: u32, targets: Run) -> (u32, u32) {
        let (call, projection) = self.heads.get_mut(&pack).expect("active keyword pack");
        let head = u32::try_from(self.projections.len()).expect("too many mapping projections");
        self.projections.push(Projection {
            targets,
            previous: projection
                .replace(head)
                .expect("first reader indexed declarations"),
        });
        (*call, head)
    }

    fn group(&self, keys: Keywords) -> Run {
        match keys {
            Keywords::Arguments(run) => run,
            Keywords::Forwarded { projection, .. } => self.projections[projection as usize].targets,
            Keywords::One(_) => unreachable!("a single field has no group"),
        }
    }

    fn explicit(&self, row: Forwarded) -> &[u32] {
        &self.operands[row.start as usize..row.mappings as usize]
    }

    fn accepts(&self, keys: Keywords, name: u32) -> bool {
        match keys {
            Keywords::Forwarded { call, .. } => self
                .explicit(self.calls[call as usize])
                .binary_search(&name)
                .is_err(),
            _ => true,
        }
    }
}

impl Solver<'_> {
    /// Only unknown keys can supply every destination. Keep named
    /// fields out of this join, and never join the mapping operands.
    pub(super) fn argument_reader(
        &mut self,
        arguments: Run,
        mut sinks: impl Iterator<Item = (u32, u32)>,
    ) -> Option<Constraint> {
        let (name, dst) = sinks.next()?;
        let Some(second) = sinks.next() else {
            return Some(Constraint::Keyword {
                keys: Keywords::One(name),
                dst,
            });
        };
        let start = self.forwarding.target_end();
        for sink in [(name, dst), second].into_iter().chain(sinks) {
            room(Table::Keywords, &mut self.forwarding.targets, 1);
            self.forwarding.targets.push(sink);
        }
        let run = self.forwarding.run(start);
        self.forwarding.targets[run.range()].sort_unstable_by_key(|&(name, _)| name);
        let rest = self.derive(Derived::KeywordRest(arguments)).0;
        // The caller still subscribes to the reader at every dispatch.
        // Only the fanout and the read itself are invariant. A pointwise
        // return supplies a caller-specific destination in this range.
        let (run, fresh) = self.forwarding.intern_direct(rest, run);
        if fresh {
            for i in run.range() {
                self.edge(rest, self.forwarding.targets[i].1, LOAD);
            }
        }
        Some(Constraint::Keyword {
            keys: Keywords::Arguments(run),
            dst: rest,
        })
    }

    fn route_field(&mut self, keys: Keywords, name: u32, value: u32) {
        let rows = &self.forwarding.targets[self.forwarding.group(keys).range()];
        if let Ok(at) = rows.binary_search_by_key(&name, |&(key, _)| key)
            && self.forwarding.accepts(keys, name)
        {
            self.edge(value, rows[at].1, LOAD);
        }
    }

    /// Each new cell costs one probe per sparse reader. When that cost
    /// reaches a reader's width, exchange it for direct cell edges. The
    /// dictionary can keep growing without revisiting that reader.
    pub(super) fn publish_keyword(&mut self, object: u32, name: u32, value: u32) {
        let Some(FieldDemand::Observed {
            readers,
            added,
            deferred,
        }) = self.fields.get_mut(&object)
        else {
            return;
        };
        // A location becomes authoritative before any subscriber runs.
        // Apart from keywords, a direct cell request can also force it.
        let mut head = self
            .forwarding
            .deferred
            .remove(&(object, name))
            .unwrap_or(NONE);
        if head != NONE {
            *deferred -= 1;
        }
        *added += 1;
        let count = *added;
        let mut at = *readers;
        let mut previous = NONE;
        while head != NONE {
            let (src, tail) = self.forwarding.sources[head as usize];
            self.edge(src, value, STORE);
            head = tail;
        }
        if let Some(mut link) = self.forwarding.waiting.remove(&(object, name)) {
            while link != NONE {
                let (target, next) = self.links.get(link);
                self.edge(value, target, LOAD);
                link = next;
            }
        }
        while at != NONE {
            let (id, next) = self.links.get(at);
            let Constraint::Keyword { keys, .. } = self.constraints.key(id).1 else {
                unreachable!("only grouped keyword readers subscribe to fields")
            };
            if count < self.forwarding.group(keys).length {
                self.route_field(keys, name, value);
                previous = at;
            } else {
                if previous == NONE {
                    let Some(FieldDemand::Observed { readers, .. }) = self.fields.get_mut(&object)
                    else {
                        unreachable!("observed dictionaries remain observed")
                    };
                    *readers = next;
                } else {
                    self.links.relink(previous, next);
                }
                self.project_direct(object, keys);
            }
            at = next;
        }
    }

    /// Both display operands and later item stores already reach the
    /// aggregate. On a held mapping its open aggregate also exposes them
    /// to unseen code. A private field adds no observer until a name is
    /// requested. Keep the original source IDs so growth and contraction
    /// before or after that request have exactly the same effect.
    pub(super) fn defer_field(&mut self, object: u32, name: u32, src: u32) -> bool {
        use std::collections::hash_map::Entry;
        if !self.stored(object) {
            return false;
        }
        let Some(FieldDemand::Observed {
            readers: NONE,
            deferred,
            ..
        }) = self.fields.get_mut(&object)
        else {
            return false;
        };
        let key = (object, name);
        let head = match self.forwarding.deferred.entry(key) {
            Entry::Occupied(row) => row.into_mut(),
            Entry::Vacant(row) => {
                if self.cells.contains_key(&key) || self.forwarding.waiting.contains_key(&key) {
                    return false;
                }
                *deferred += 1;
                row.insert(NONE)
            }
        };
        let (index, _) = self.forwarding.sources.insert_full((src, *head));
        *head = u32::try_from(index)
            .ok()
            .filter(|&i| i != NONE)
            .expect("too many deferred field sources");
        true
    }

    pub(super) fn observe_name(&mut self, object: u32, name: u32, target: u32) {
        if let Some(&field) = self.cells.get(&(object, name)) {
            self.edge(field, target, LOAD);
        } else if self.forwarding.deferred.contains_key(&(object, name)) {
            let field = self.cell(object, name);
            self.edge(field, target, LOAD);
        } else {
            let head = self
                .forwarding
                .waiting
                .entry((object, name))
                .or_insert(NONE);
            self.links.prepend(head, target);
        }
    }

    fn project_direct(&mut self, object: u32, keys: Keywords) {
        for i in self.forwarding.group(keys).range() {
            let (name, target) = self.forwarding.targets[i];
            if self.forwarding.accepts(keys, name) {
                self.observe_name(object, name, target);
            }
        }
    }

    /// Probe the smaller side. If the object has more cells than the
    /// call can consume, use direct lookups and keep no group listener.
    pub(super) fn project_fields(&mut self, object: u32, id: u32, keys: Keywords, dst: u32) {
        if let Keywords::One(name) = keys {
            self.observe_name(object, name, dst);
            return;
        }
        let targets = self.forwarding.group(keys);
        // Deferred fields do not appear in the materialized cell list.
        // Direct requests also subscribe to future stores of absent names.
        if matches!(self.fields.get(&object),Some(FieldDemand::Observed {deferred,..}) if *deferred!=0)
        {
            self.project_direct(object, keys);
            return;
        }
        let first = self.object_cells[object as usize];
        let mut at = first;
        for _ in targets.range() {
            if at == NONE {
                break;
            }
            at = self.cell_rows[at as usize].2;
        }
        if at != NONE {
            self.project_direct(object, keys);
            return;
        }
        let Some(FieldDemand::Observed { readers, .. }) = self.fields.get_mut(&object) else {
            unreachable!("activate the dictionary before observing its fields")
        };
        self.links.prepend(readers, id);
        at = first;
        while at != NONE {
            let (name, value, next) = self.cell_rows[at as usize];
            if name != self.words.rest {
                self.route_field(keys, name, value);
            }
            at = next;
        }
    }

    /// An unknown value and its effects reach exactly the same fields.
    /// Split only where explicit names can overlap. Every fully covered
    /// interval has one reusable fanout, even across unrelated callers.
    /// Endpoints identify it because each field enters one projection.
    fn forward_rest(&mut self, mut src: u32, run: Run, mut filter: Option<Forwarded>) -> bool {
        let fields = &self.forwarding.targets[run.range()];
        let (low, first) = fields[0];
        let (high, last) = fields[fields.len() - 1];
        if let Some(row) = filter {
            let explicit = self.forwarding.explicit(row);
            let at = explicit.partition_point(|&key| key < low);
            if explicit.get(at).is_none_or(|&key| key > high) {
                filter = None;
            } else if low == high {
                return false;
            }
        }
        if filter.is_none() {
            let (dst, fresh) = if first == last {
                (first, false)
            } else {
                self.derive(Derived::KeywordRange(first, last))
            };
            self.edge(src, dst, LOAD);
            self.resume_shared(dst, |this| this.request(src));
            if !fresh {
                return true;
            }
            src = dst;
        }
        let half = run.length / 2;
        let left = Run {
            start: run.start,
            length: half,
        };
        let right = Run {
            start: run.start + half,
            length: run.length - half,
        };
        // Both sides must install their edges.
        self.forward_rest(src, left, filter) | self.forward_rest(src, right, filter)
    }

    fn forward_keys(&mut self, call: u32, projection: u32) {
        let row = self.forwarding.calls[call as usize];
        let targets = self.forwarding.projections[projection as usize].targets;
        let keys = Keywords::Forwarded { call, projection };
        let (keys, dst) = if targets.length == 1 {
            let (name, field) = self.forwarding.targets[targets.start as usize];
            if !self.forwarding.accepts(keys, name) {
                return;
            }
            (Keywords::One(name), field)
        } else {
            let dst = self.derive(Derived::KeywordRest(row.arguments)).0;
            if !self.forward_rest(dst, targets, Some(row)) {
                return;
            }
            (keys, dst)
        };
        self.resume_shared(dst, |this| {
            for i in row.mappings..row.end {
                this.watch(
                    this.forwarding.operands[i as usize],
                    Constraint::Keyword { keys, dst },
                );
            }
        });
    }

    pub(super) fn forward_mapping(&mut self, pack: u32, arguments: Run, slots: &IntMap<u32, u32>) {
        let call = self
            .forwarding
            .input(slots, arguments, &self.arguments[arguments.range()]);
        let Some(mut at) = self.forwarding.attach(pack, call) else {
            return;
        };
        while at != NONE {
            self.forward_keys(call, at);
            at = self.forwarding.projections[at as usize].previous;
        }
    }

    /// A pack's fields alias every requesting caller. Forward each name
    /// once, but register the effects of every reader, including readers
    /// arriving after the field has already received a value.
    pub(super) fn project_pack(
        &mut self,
        pack: u32,
        function: &extent::Function,
        keys: Keywords,
        dst: u32,
    ) {
        self.forwarding.activate(pack, function);
        let start = self.forwarding.target_end();
        let count = match keys {
            Keywords::One(_) => 1,
            _ => self.forwarding.group(keys).length,
        };
        for index in 0..count {
            let (name, target) = match keys {
                Keywords::One(name) => (name, dst),
                _ => {
                    let run = self.forwarding.group(keys);
                    self.forwarding.targets[(run.start + index) as usize]
                }
            };
            if !self.forwarding.accepts(keys, name) {
                continue;
            }
            let field = self.cell(pack, name);
            self.edge(field, target, LOAD);
            room(Table::Keywords, &mut self.forwarding.covered, 1);
            if self.forwarding.covered.insert((pack, name)) {
                room(Table::Keywords, &mut self.forwarding.targets, 1);
                self.forwarding.targets.push((name, field));
            }
            if matches!(keys, Keywords::Forwarded { .. }) {
                self.resume_shared(target, |this| this.request(field));
            } else {
                self.request(field);
            }
        }
        let targets = self.forwarding.run(start);
        if targets.length != 0 {
            let (mut at, projection) = self.forwarding.observe(pack, targets);
            while at != NONE {
                let (call, previous) = self.forwarding.bindings[at as usize];
                self.forward_keys(call, projection);
                at = previous;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::image::tests::Program;
    use super::*;
    use crate::value::Scalar;

    #[test]
    fn grouped_reads_share_fanout_only_for_the_same_source_and_destinations() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            s.settle();
            let a = s.names.id("a");
            let b = s.names.id("b");
            let left = s.value();
            let right = s.value();
            let projected = s.value();
            let values = s.value();
            let other = s.value();
            let args = s.pass(&[(Pass::Mapping, values)]);
            let separate = s.pass(&[(Pass::Mapping, other)]);
            let first = s
                .argument_reader(args, [(a, left), (b, right)].into_iter())
                .unwrap();
            let end = s.forwarding.target_end();
            let again = s
                .argument_reader(args, [(b, right), (a, left)].into_iter())
                .unwrap();
            assert_eq!(again, first);
            assert_eq!(s.forwarding.target_end(), end);
            let second = s
                .argument_reader(args, [(a, projected), (b, right)].into_iter())
                .unwrap();
            assert_ne!(second, first);
            let independent = s
                .argument_reader(separate, [(a, left), (b, right)].into_iter())
                .unwrap();
            assert_ne!(independent, first);
            let Constraint::Keyword { dst, .. } = first else {
                unreachable!()
            };
            let Constraint::Keyword { dst: other_dst, .. } = independent else {
                unreachable!()
            };
            assert_ne!(dst, other_dst);
            let x = s.scalar(Scalar::Str("input".into()));
            let y = s.scalar(Scalar::Str("separate".into()));
            s.add(dst, x);
            s.add(other_dst, y);
            s.settle();
            for sink in [left, right, projected] {
                assert!(s.sets.contains(s.root(sink), x));
                assert_eq!(s.sets.contains(s.root(sink), y), sink != projected);
            }
        }
    }

    #[test]
    fn each_mapping_run_meets_each_pack_and_field_once() {
        let mut f = Forwarding::default();
        let rows = [
            (Pass::Keyword(7), 10),
            (Pass::Mapping, 11),
            (Pass::Mapping, 12),
        ];
        let arguments = Run {
            start: 5,
            length: 3,
        };
        let mut slots = IntMap::default();
        slots.insert(7, NONE);
        let first = f.input(&slots, arguments, &rows);
        // Callees may bind the explicit spelling to different formals.
        slots.insert(7, 33);
        assert_eq!(f.input(&slots, arguments, &rows), first);
        assert_eq!(f.operands, [7, 11, 12]);
        assert_eq!(f.attach(1, first), Some(NONE));
        assert_eq!(f.attach(1, first), None);
        f.heads.get_mut(&1).unwrap().1 = Some(NONE);
        let (head, projection) = f.observe(
            1,
            Run {
                start: 0,
                length: 1,
            },
        );
        assert_eq!(f.bindings[head as usize], (first, NONE));
        assert_eq!(f.attach(1, first), None);
        assert_eq!(f.attach(2, first), Some(NONE));
        let other = f.input(
            &slots,
            Run {
                start: 8,
                length: 3,
            },
            &[
                (Pass::Keyword(7), 10),
                (Pass::Mapping, 11),
                (Pass::Mapping, 15),
            ],
        );
        assert_eq!(f.attach(1, other), Some(projection));
        assert_eq!(f.bindings[f.heads[&1].0 as usize], (other, head));
        assert_eq!(f.bindings.len(), 3);
    }

    #[test]
    fn held_fields_share_only_history_and_keep_past_and_future_sources() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            s.settle();
            let d = s.object(Kind::Container, s.words.dict, NONE);
            let other = s.object(Kind::Container, s.words.dict, NONE);
            let a = s.names.id("a");
            let b = s.names.id("b");
            let first = s.value();
            let second = s.value();
            let x = s.scalar(Scalar::Str("x".into()));
            let y = s.scalar(Scalar::Str("y".into()));
            s.add(first, x);
            for object in [d, other] {
                s.fields.insert(
                    object,
                    FieldDemand::Observed {
                        readers: NONE,
                        added: 0,
                        deferred: 0,
                    },
                );
                assert!(!s.defer_field(object, a, first));
                s.hold_cells(object);
                let rest = s.cell(object, s.words.rest);
                s.edge(first, rest, STORE);
                assert!(s.defer_field(object, a, first));
                assert!(!s.cells.contains_key(&(object, a)));
            }
            assert_eq!(s.forwarding.sources.len(), 1);
            let dst = s.value();
            let next = s.value();
            let group = s
                .argument_reader(Run::default(), [(a, dst), (b, next)].into_iter())
                .unwrap();
            let Constraint::Keyword { keys, dst: rest } = group else {
                unreachable!()
            };
            s.project_fields(d, NONE, keys, rest);
            assert!(s.cells.contains_key(&(d, a)));
            assert!(!s.cells.contains_key(&(other, a)));
            assert!(!s.defer_field(d, b, second));
            s.write(d, b, second);
            assert!(s.defer_field(other, a, second));
            let late = s.cell(other, a);
            s.add(second, y);
            s.settle();
            for (target, member, absent) in [(dst, x, y), (next, y, x)] {
                assert!(s.sets.contains(s.root(target), member));
                assert!(!s.sets.contains(s.root(target), absent));
            }
            assert!(s.sets.contains(s.root(late), x));
            assert!(s.sets.contains(s.root(late), y));
            assert!(s.forwarding.deferred.is_empty());
        }
    }
}
