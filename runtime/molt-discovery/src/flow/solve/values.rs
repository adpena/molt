//! Worklist values, copy edges, cycle contraction and watcher delivery.

use super::*;

impl Solver<'_> {
    pub(super) fn value(&mut self) -> u32 {
        let id = self.parent.len() as u32;
        self.grow_values(id as usize + 1);
        id
    }

    pub(super) fn grow_values(&mut self, length: usize) {
        self.parent.extend(self.parent.len() as u32..length as u32);
        self.sets.grow(length);
        self.queued.resize(length, Pending::Idle);
        self.edges.resize(length, NONE);
        self.watchers.resize(length, NONE);
    }

    pub(super) fn find(&mut self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            let up = self.parent[self.parent[value as usize] as usize];
            self.parent[value as usize] = up;
            value = up;
        }
        value
    }

    pub(super) fn root(&self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            value = self.parent[value as usize];
        }
        value
    }

    pub(super) fn enqueue(&mut self, value: u32) {
        let state = &mut self.queued[value as usize];
        if *state == Pending::Escape {
            return;
        }
        if value == self.held_values
            || self
                .sets
                .delta(value)
                .first()
                .is_some_and(|(i, b)| *i == 0 && b & 1 != 0)
        {
            *state = Pending::Escape;
            self.escapes.push_back(value);
        } else if *state == Pending::Idle {
            *state = Pending::Copy;
            if self.options.order == WorkOrder::Newest {
                self.queue.push_front(value);
            } else {
                self.queue.push_back(value);
            }
        }
    }

    /// After process escape every concrete object arrives at its producer.
    /// STAR and ANY are abstract sentinels, so wait for both before
    /// discarding input edges to this sink.
    fn complete_sink(&self) -> bool {
        self.state_held
            && self
                .sets
                .full(self.held_values)
                .first()
                .is_some_and(|&(word, bits)| word == 0 && bits & 3 == 3)
    }

    pub(super) fn join(&mut self, value: u32, added: &[Chunk]) {
        let value = self.find(value);
        let open = |set: &[Chunk]| set.first().is_some_and(|row| row.0 == 0 && row.1 & 1 == 1);
        let sinks = [self.held_values, self.allocated].map(|sink| self.root(sink));
        let [held, _] = sinks;
        if !sinks.contains(&value) && (open(added) || open(self.sets.full(value))) {
            // An open value subsumes identities for specialization. Concrete
            // operands can still give additional import obligations. Preserve
            // those witnesses locally while sending escape facts to one sink.
            let absorbed = self.complete_sink();
            if !open(self.sets.full(value)) {
                if !absorbed {
                    let before = self.sets.full(value).to_vec();
                    self.sets.join(held, &before);
                }
                self.sets.join(value, &[(0, 1)]);
            }
            if !absorbed {
                self.sets.join(held, added);
            }
            self.sets.join_operands(value, added, &self.operand);
            if !self.sets.delta(held).is_empty() {
                self.enqueue(held);
            }
        } else {
            self.sets.join(value, added);
        }
        if !self.sets.delta(value).is_empty() {
            self.enqueue(value);
        }
    }

    pub(super) fn add(&mut self, value: u32, object: u32) -> Given {
        // Object IDs exist for unentered definitions too. Only publication
        // by an active transfer proves an allocation. Copies need no new
        // fact. Even a dropped result can remain reachable on the heap.
        let bit = [(object >> 6, 1 << (object & 63))];
        if object > ANY && !self.held[object as usize] {
            // Before the first heap walk, remember the allocations that
            // existed. Afterwards an allocation escapes at its producer.
            let sink = if self.state_held {
                self.held_values
            } else {
                self.allocated
            };
            self.join(sink, &bit);
        }
        if value != self.void {
            self.join(value, &bit);
        }
        Given::to(value)
    }

    /// A rule makes `value` open: unseen code can put each object there.
    pub(super) fn open(&mut self, value: u32) -> Given {
        self.add(value, STAR)
    }

    pub(super) fn edge(&mut self, src: u32, dst: u32, family: usize) -> Given {
        let given = Given::to(dst);
        if dst == self.void {
            return given;
        }
        let (src, dst) = (self.find(src), self.find(dst));
        if src == dst
            || (dst == self.held_values && self.complete_sink())
            || !self.edge_seen.insert((src, dst))
        {
            return given;
        }
        self.edge_counts[family] += 1;
        self.links.push((dst, self.edges[src as usize]));
        self.edges[src as usize] = self.links.len() as u32 - 1;
        let mut copied = std::mem::take(&mut self.copied);
        copied.clear();
        copied.extend_from_slice(self.sets.full(src));
        self.join(dst, &copied);
        self.copied = copied;
        given
    }

    pub(super) fn watch(&mut self, value: u32, constraint: Constraint) -> Given {
        let given = Given::to(constraint.result().unwrap_or(self.void));
        let value = self.find(value);
        let (index, fresh) = self.constraints.insert_full((value, constraint));
        let id = u32::try_from(index).expect("watcher ID overflow");
        self.requester(id);
        if !fresh {
            return given;
        }
        self.constraint_cause.push(self.now);
        self.done.push(0);
        self.links.push((id, self.watchers[value as usize]));
        self.watchers[value as usize] = self.links.len() as u32 - 1;
        // The queued delta reaches the new watcher; give it the rest now.
        let (mut seen, mut members) = (Vec::new(), Vec::new());
        self.sets.seen(value, &mut seen);
        sets::members(&seen, &mut members);
        self.feed(value, id, &seen, &members);
        given
    }

    /// An edge that moved nothing between equal sets may close a cycle.
    pub(super) fn try_cycle(&mut self, src: u32, dst: u32) {
        let (src, dst) = (self.find(src), self.find(dst));
        let sinks = [self.held_values, self.allocated].map(|sink| self.root(sink));
        if src == dst || sinks.contains(&src) || !self.cycle_tried.insert((src, dst)) {
            return;
        }
        let mut seen = IntSet::default();
        let mut path = vec![(dst, self.edges[dst as usize])];
        seen.insert(dst);
        while let Some(&mut (_, ref mut edge)) = path.last_mut() {
            if *edge == NONE {
                path.pop();
                continue;
            }
            let (target, next) = self.links[*edge as usize];
            *edge = next;
            self.report.cycle_visits += 1;
            if self.report.cycle_visits.is_multiple_of(1 << 16) && self.late() {
                return;
            }
            let target = self.find(target);
            if target == src {
                let nodes: Vec<u32> = path.iter().map(|row| row.0).collect();
                for node in nodes {
                    self.merge(src, node);
                }
                self.report.cycles += 1;
                return;
            }
            if self.sets.full(target) == self.sets.full(src) && seen.insert(target) {
                path.push((target, self.edges[target as usize]));
            }
        }
    }

    /// The payloads of a linked list.
    pub(super) fn list(&self, mut at: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::from_fn(move || {
            if at == NONE {
                return None;
            }
            let (payload, next) = self.links[at as usize];
            at = next;
            Some(payload)
        })
    }

    /// Does `first` have fewer edges and watchers than `second`? It walks no
    /// further than the shorter of the two.
    fn shorter(&self, first: u32, second: u32) -> bool {
        let start = |value: u32| [self.edges[value as usize], self.watchers[value as usize]];
        let step = |at: &mut [u32; 2]| {
            let side = usize::from(at[0] == NONE);
            if at[side] == NONE {
                return false;
            }
            at[side] = self.links[at[side] as usize].1;
            true
        };
        let (mut one, mut two) = (start(first), start(second));
        loop {
            if !step(&mut two) {
                return false;
            }
            if !step(&mut one) {
                return true;
            }
        }
    }

    /// Give the edges and the constraints of one side of a merge what only
    /// the other side saw.
    pub(super) fn catch_up(&mut self) -> bool {
        let Some((value, [edges, watchers], news)) = self.missed.pop() else {
            return false;
        };
        for target in edges {
            self.join(target, &news);
        }
        if watchers.is_empty() {
            return true;
        }
        let mut members = Vec::new();
        sets::members(&news, &mut members);
        for constraint in watchers {
            self.feed(value, constraint, &news, &members);
        }
        true
    }

    /// Give `members`, which are the objects of `chunks`, to a constraint
    /// of `value`.
    pub(super) fn feed(&mut self, value: u32, id: u32, chunks: &[Chunk], members: &[u32]) {
        // A queued catch-up can outlive a second merge of its receiver.
        let value = self.find(value);
        self.fed += members.len() as u64;
        let open = self.sets.contains(value, STAR)
            && ![self.root(self.held_values), self.root(self.allocated)].contains(&value);
        // A transfer may register another watcher and move the index.
        let (_, constraint) = self.constraints[id as usize];
        let bind = match constraint {
            Constraint::Bind { dst, .. } => Some(dst),
            _ => None,
        };
        let plain = |this: &Self, high: u32| this.plain.get(high as usize).copied().unwrap_or(0);
        if let Some(dst) = bind {
            // Most of what a lookup finds binds to itself, so it goes to the
            // result as one set.
            if dst != self.void {
                let mut same = std::mem::take(&mut self.copied);
                same.clear();
                same.extend(
                    chunks
                        .iter()
                        .map(|&(high, bits)| (high, bits & plain(self, high)))
                        .filter(|row| row.1 != 0),
                );
                if !same.is_empty() {
                    self.join(dst, &same);
                }
                self.copied = same;
            }
        }
        for &object in members {
            if bind.is_some() && plain(self, object >> 6) >> (object & 63) & 1 == 1 {
                continue;
            }
            self.apply(id, constraint, object, open && object != STAR);
        }
    }

    pub(super) fn merge(&mut self, keep: u32, gone: u32) {
        let (keep, gone) = (self.find(keep), self.find(gone));
        if keep == gone {
            return;
        }
        // The side with the shorter lists moves, so a value that joins a
        // large cycle costs what it has and not what the cycle has.
        let (keep, gone) = if self.shorter(keep, gone) {
            (gone, keep)
        } else {
            (keep, gone)
        };
        self.parent[gone as usize] = keep;
        // Each side still has to see what only the other side saw. What
        // neither saw is the news of the merged value.
        let (of_gone, of_keep) = self.sets.merge(keep, gone);
        let mut lists = [Vec::new(), Vec::new()];
        for (column, list) in [&self.edges, &self.watchers].into_iter().zip(&mut lists) {
            let mut at = column[gone as usize];
            while at != NONE {
                list.push(at);
                at = self.links[at as usize].1;
            }
        }
        if !of_gone.is_empty() {
            let news = [
                self.list(self.edges[keep as usize]).collect(),
                self.list(self.watchers[keep as usize]).collect(),
            ];
            self.missed.push((keep, news, of_gone));
        }
        if !of_keep.is_empty() {
            let news = [0, 1].map(|side: usize| {
                (lists[side].iter())
                    .map(|&at| self.links[at as usize].0)
                    .collect()
            });
            self.missed.push((keep, news, of_keep));
        }
        let [edges, watchers] = lists;
        for at in edges {
            let target = self.find(self.links[at as usize].0);
            if target != keep && self.edge_seen.insert((keep, target)) {
                self.links[at as usize].1 = self.edges[keep as usize];
                self.edges[keep as usize] = at;
            }
        }
        for at in watchers {
            // One subscription per original input. Preserve both histories
            // when their values coalesce after a cycle.
            self.links[at as usize].1 = self.watchers[keep as usize];
            self.watchers[keep as usize] = at;
        }
        let whole = self.sets.full(keep);
        if !self.complete_sink()
            && whole
                .first()
                .is_some_and(|row| row.0 == 0 && row.1 & 1 == 1)
        {
            let whole = whole.to_vec();
            self.join(self.held_values, &whole);
        }
        if !self.sets.delta(keep).is_empty() {
            self.enqueue(keep);
        }
    }
}
