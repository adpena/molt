//! Join dictionary fields with the keyword parameters that consume them.
//! Each run is immutable. Readers retain indices across new calls and writes.

use super::*;

/// Only mappings can forward keys. Explicit names shadow their own
/// call's mappings. Keep both runs together, with no per-call allocator.
#[derive(Clone, Copy)]
struct Forwarded {
    arguments: Run,
    start: u32,
    mappings: u32,
    end: u32,
    previous: u32,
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
    calls: Vec<Forwarded>,
    projections: Vec<Projection>,
    operands: Vec<u32>,
    /// Sorted runs of (keyword, destination). The original ids remain
    /// valid even when copy cycles merge the destination values.
    targets: Vec<(u32, u32)>,
    /// Declared parameters and already requested fields never need a
    /// second upstream projection. Both still admit stores to the pack.
    covered: IntSet<(u32, u32)>,
    /// An absent name has no value until its first store. Track exact
    /// readers separately so demand cannot inflate the dictionary.
    waiting: IntMap<(u32, u32), u32>,
}

impl Forwarding {
    pub(super) fn bytes(&self) -> usize {
        self.heads.capacity() * (size_of::<(u32, (u32, Option<u32>))>() + 1)
            + self.calls.capacity() * size_of::<Forwarded>()
            + self.projections.capacity() * size_of::<Projection>()
            + self.operands.capacity() * size_of::<u32>()
            + self.targets.capacity() * size_of::<(u32, u32)>()
            + self.covered.capacity() * (size_of::<(u32, u32)>() + 1)
            + self.waiting.capacity() * (size_of::<((u32, u32), u32)>() + 1)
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

    fn record(
        &mut self,
        pack: u32,
        slots: &IntMap<u32, u32>,
        arguments: Run,
        rows: &[Argument],
    ) -> (u32, u32) {
        let start = self.offset();
        self.operands.extend(slots.keys().copied());
        self.operands[start as usize..].sort_unstable();
        let mappings = self.offset();
        self.operands.extend(
            rows.iter()
                .filter_map(|&(pass, value)| (pass == Pass::Mapping).then_some(value)),
        );
        let end = self.offset();
        let (call, projection) = self.heads.entry(pack).or_insert((NONE, None));
        let row = Forwarded {
            arguments,
            start,
            mappings,
            end,
            previous: *call,
        };
        *call = u32::try_from(self.calls.len()).expect("too many mapping calls");
        self.calls.push(row);
        (*call, projection.unwrap_or(NONE))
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
        self.forwarding.targets.extend([(name, dst), second]);
        self.forwarding.targets.extend(sinks);
        let run = self.forwarding.run(start);
        self.forwarding.targets[run.range()].sort_unstable_by_key(|&(name, _)| name);
        let rest = self.derive(Derived::KeywordRest(arguments)).0;
        for i in run.range() {
            self.edge(rest, self.forwarding.targets[i].1, LOAD);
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
        let Some(FieldDemand::Observed { readers, added }) = self.fields.get_mut(&object) else {
            return;
        };
        *added += 1;
        let count = *added;
        let mut at = *readers;
        let mut previous = NONE;
        if let Some(mut link) = self.forwarding.waiting.remove(&(object, name)) {
            while link != NONE {
                let (target, next) = self.links[link as usize];
                self.edge(value, target, LOAD);
                link = next;
            }
        }
        while at != NONE {
            let (id, next) = self.links[at as usize];
            let Constraint::Keyword { keys, .. } = self.constraints[id as usize].1 else {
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
                    self.links[previous as usize].1 = next;
                }
                self.project_direct(object, keys);
            }
            at = next;
        }
    }

    pub(super) fn observe_name(&mut self, object: u32, name: u32, target: u32) {
        if let Some(&field) = self.cells.get(&(object, name)) {
            self.edge(field, target, LOAD);
        } else {
            let head = self
                .forwarding
                .waiting
                .entry((object, name))
                .or_insert(NONE);
            let link = u32::try_from(self.links.len()).expect("link id overflow");
            self.links.push((target, *head));
            *head = link;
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
        let head = u32::try_from(self.links.len()).expect("link id overflow");
        self.links.push((id, *readers));
        *readers = head;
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
        let (call, mut at) =
            self.forwarding
                .record(pack, slots, arguments, &self.arguments[arguments.range()]);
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
            if self.forwarding.covered.insert((pack, name)) {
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
                self.forward_keys(at, projection);
                at = self.forwarding.calls[at as usize].previous;
            }
        }
    }
}
