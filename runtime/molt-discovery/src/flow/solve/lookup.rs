//! Class order, inherited attributes and special method resolution.

use super::*;

/// Tail of a private ring of names waiting for base lookup. Links share
/// storage with ordinary subscriptions but never their heads or tails.
pub(super) struct PendingNames(u32);

impl Default for PendingNames {
    fn default() -> Self {
        Self(NONE)
    }
}

impl PendingNames {
    fn push(&mut self, links: &mut watchers::Subscriptions, name: u32) {
        let tail = self.0;
        if tail == NONE {
            links.prepend(&mut self.0, name);
            links.relink(self.0, self.0);
        } else {
            self.0 = links.get(tail).1;
            links.prepend(&mut self.0, name);
            links.relink(tail, self.0);
        }
    }

    fn pop(&mut self, links: &mut watchers::Subscriptions) -> Option<u32> {
        if self.0 == NONE {
            return None;
        }
        let head = links.get(self.0).1;
        let (name, next) = links.get(head);
        if head == self.0 {
            self.0 = NONE;
        } else {
            links.relink(self.0, next);
        }
        Some(name)
    }
}

impl Solver<'_> {
    /// What `name` finds on `class` and its bases, before binding.
    pub(super) fn lookup(&mut self, class: u32, name: u32) -> u32 {
        if let Some(&value) = self.lookups.get(&(class, name)) {
            self.request(value);
            return value;
        }
        let value = self.value();
        room(Table::Lookups, &mut self.lookups, 1);
        self.lookups.insert((class, name), value);
        self.shared(value, |this| this.look(class, name, value));
        value
    }

    fn look(&mut self, class: u32, name: u32, value: u32) {
        // A class read queues annotation regions and copy edges. It does
        // not run a transfer before this decision. The class body supplied
        // every definite name at installation, before the first lookup.
        self.read(class, name, value);
        let key = (class, name);
        if self.stored(class) || self.indefinite_all.contains(&class) {
            self.definite.remove(&key);
        } else if self.definite.contains(&key) {
            self.deferred_lookups
                .entry(class)
                .or_default()
                .push(&mut self.links, name);
            return;
        }
        self.inherit(class, name, value);
    }

    /// A deletion requests the lookup even when it already sees the
    /// bases. Only an existing local hit needs a new subscription.
    pub(super) fn uncover(&mut self, class: u32, name: u32) {
        let key = (class, name);
        if self.indefinite.insert(key) {
            let deferred = self.definite.remove(&key) && self.lookups.contains_key(&key);
            let found = self.lookup(class, name);
            if deferred {
                self.inherit(class, name, found);
            }
        }
    }

    pub(super) fn uncover_all(&mut self, class: u32) {
        self.indefinite_all.insert(class);
        self.release_lookups(class);
    }

    /// Pop before subscribing. A nested search can release the remaining
    /// names in order or promote a particular name ahead of its turn.
    pub(super) fn release_lookups(&mut self, class: u32) {
        while let Some(queue) = self.deferred_lookups.get_mut(&class) {
            let Some(name) = queue.pop(&mut self.links) else {
                self.deferred_lookups.remove(&class);
                return;
            };
            if self.definite.remove(&(class, name)) {
                let dst = self.lookups[&(class, name)];
                self.inherit(class, name, dst);
            }
        }
    }

    fn inherit(&mut self, class: u32, name: u32, dst: u32) {
        let bases = self.classes[self.a[class as usize] as usize].bases;
        self.shared(dst, |this| {
            this.watch(bases, Constraint::Inherit { name, dst });
        });
    }

    /// What the type of `receiver` gives for `name`, bound to it. Every
    /// caller shares it, so it runs for no one frame.
    pub(super) fn special(&mut self, receiver: u32, name: u32) -> u32 {
        if let Some(&value) = self.bound_lookups.get(&(receiver, name)) {
            self.request(value);
            return value;
        }
        let value = self.value();
        room(Table::BoundLookups, &mut self.bound_lookups, 1);
        self.bound_lookups.insert((receiver, name), value);
        let types = if self.kind[receiver as usize] == Kind::Class {
            self.classes[self.a[receiver as usize] as usize].metas
        } else {
            self.classes_of(receiver)
        };
        let row = Constraint::Meta {
            receiver,
            name,
            dst: value,
            from: NONE,
        };
        self.shared(value, |this| {
            this.watch(types, row);
        });
        value
    }

    /// Each definition of `name` in `class` and in all its bases.
    pub(super) fn every_definition(&mut self, class: u32, name: u32) -> u32 {
        self.memo(Derived::Every(class, name), |this, value| {
            this.read(class, name, value);
            let bases = this.classes[this.a[class as usize] as usize].bases;
            this.watch(bases, Constraint::InheritAll { name, dst: value });
        })
    }

    /// Each definition of `name` after `above` in the search order of
    /// `class`.
    pub(super) fn definitions_after(&mut self, class: u32, above: u32, name: u32) -> u32 {
        if above == NONE {
            return self.every_definition(class, name);
        }
        self.memo(Derived::After(class, above, name), |this, value| {
            if this.order(class, above) == Order::Free {
                this.read(class, name, value);
            } else {
                let rows = this.order_reads.entry((class, above)).or_default();
                rows.push((name, value));
            }
            let bases = this.classes[this.a[class as usize] as usize].bases;
            let row = Constraint::InheritAfter {
                above,
                name,
                dst: value,
            };
            this.watch(bases, row);
        })
    }

    pub(super) fn below(&mut self, class: u32, above: u32) -> u32 {
        self.memo(Derived::Below(class, above), |this, value| {
            if class == above {
                this.add(value, ANY);
            } else {
                let bases = this.classes[this.a[class as usize] as usize].bases;
                this.watch(bases, Constraint::Below { above, dst: value });
            }
        })
    }

    /// `super()` takes an instance of a subclass, or an object whose own
    /// `__class__` says that it is one.
    pub(super) fn accepted(&mut self, class: u32, above: u32) -> u32 {
        self.memo(Derived::Accepted(class, above), |this, value| {
            for own in [this.class_name, this.words.getattribute] {
                let found = this.lookup(class, own);
                this.watch(found, Constraint::Accept { dst: value });
            }
            let below = this.below(class, above);
            this.edge(below, value, COPY);
        })
    }

    pub(super) fn order(&mut self, class: u32, above: u32) -> Order {
        let key = (class, above);
        if let Some(&order) = self.orders.get(&key) {
            return order;
        }
        if class == above {
            self.orders.insert(key, Order::Before);
            return Order::Before;
        }
        self.orders.insert(key, Order::Open);
        self.compared.entry(class).or_default().push(above);
        for base in self.base_values(class) {
            self.watch(base, Constraint::Order { class, above });
        }
        self.compare(class, above);
        self.orders[&key]
    }

    /// The value of each base expression that gives one base.
    fn base_values(&self, class: u32) -> Vec<u32> {
        let row = &self.classes[self.a[class as usize] as usize];
        let module = &self.modules[row.module as usize];
        let bases = module.extent.classes[row.local as usize].bases;
        bases
            .range()
            .map(|at| self.arguments[at + module.argument as usize])
            .filter(|row| row.0 == Pass::Positional)
            .map(|row| row.1)
            .collect()
    }

    pub(super) fn compare(&mut self, class: u32, above: u32) {
        let key = (class, above);
        if class == above || self.orders[&key] == Order::Free {
            return;
        }
        let mut order = Order::Free;
        if !self.stored(class) && !self.rebased.contains(&class) {
            for base in self.base_values(class) {
                let mut members = Vec::new();
                self.sets.full(self.root(base)).members(&mut members);
                let mut one = if members.is_empty() {
                    Order::Open
                } else {
                    Order::Before
                };
                for object in members {
                    let theirs = if self.kind[object as usize] == Kind::Class {
                        let users = self.order_users.entry((object, above)).or_default();
                        if !users.contains(&class) {
                            users.push(class);
                        }
                        self.order(object, above)
                    } else {
                        Order::Free
                    };
                    match theirs {
                        Order::Free => one = Order::Free,
                        Order::Open if one == Order::Before => one = Order::Open,
                        _ => {}
                    }
                }
                match one {
                    Order::Before => {
                        order = Order::Before;
                        break;
                    }
                    Order::Open => order = Order::Open,
                    Order::Free => {}
                }
            }
        }
        if self.orders.insert(key, order) == Some(order) {
            return;
        }
        if order == Order::Free {
            for (name, dst) in self.order_reads.remove(&key).unwrap_or_default() {
                self.read(class, name, dst);
            }
        }
        for user in self.order_users.get(&key).cloned().unwrap_or_default() {
            self.compare(user, above);
        }
    }

    /// Unseen code or an assignment can change the bases of `class`.
    pub(super) fn reorder(&mut self, class: u32) {
        for above in self.compared.get(&class).cloned().unwrap_or_default() {
            self.compare(class, above);
        }
    }

    pub(super) fn call(&mut self, callee: u32, arguments: Run, dst: u32, from: u32) -> Given {
        let site = self.call_sites.intern(CallOperands {
            arguments,
            dst,
            from,
        });
        self.watch(callee, Constraint::Call { site })
    }

    pub(super) fn pass(&mut self, rows: &[Argument]) -> Run {
        if let Some(&run) = self.runs.get(rows) {
            return run;
        }
        let run = Run {
            start: self.arguments.len() as u32,
            length: rows.len() as u32,
        };
        room(Table::Arguments, &mut self.arguments, rows.len());
        room(Table::Arguments, &mut self.runs, 1);
        self.arguments.extend_from_slice(rows);
        self.runs.insert(rows.into(), run);
        run
    }

    /// The value for `key`, and whether this call made it.
    pub(super) fn derive(&mut self, key: Derived) -> (u32, bool) {
        if let Some(&value) = self.derived.get(&key) {
            return (value, false);
        }
        let value = self.value();
        room(Table::Derived, &mut self.derived, 1);
        self.derived.insert(key, value);
        (value, true)
    }

    /// The value for `key`. Its first request runs `body`, and each request
    /// has the effects of it.
    pub(super) fn memo(&mut self, key: Derived, body: impl FnOnce(&mut Self, u32)) -> u32 {
        let (value, new) = self.derive(key);
        if new {
            self.shared(value, |this| body(this, value));
        } else {
            self.request(value);
        }
        value
    }

    /// The language calls a slot of `object`. Also: did its type alone decide
    /// what this did?
    pub(super) fn slot(
        &mut self,
        object: u32,
        name: u32,
        arguments: Run,
        dst: u32,
        from: u32,
    ) -> (Given, bool) {
        let kind = self.kind[object as usize];
        match kind {
            Kind::Instance | Kind::Class => {
                let callee = self.special(object, name);
                (self.call(callee, arguments, dst, from), false)
            }
            Kind::Star => {
                self.demand_native(name, NativeDemand::Slot);
                (
                    self.open_operation(OpenOperation::Operator, NONE, arguments, dst),
                    false,
                )
            }
            // The extent emits the comparisons with the elements.
            Kind::Container | Kind::Space if name == self.words.contains => {
                (self.add(dst, ANY), true)
            }
            // An asynchronous generator gives itself; an await reads it.
            Kind::Container if name == self.words.aiter || name == self.words.anext => {
                (self.add(dst, object), false)
            }
            Kind::Any
            | Kind::Constant
            | Kind::Text
            | Kind::Module
            | Kind::Space
            | Kind::Function
            | Kind::Container
            | Kind::Bound
            | Kind::Native
            | Kind::Finder
            | Kind::Names
            | Kind::Super => {
                if kind == Kind::Module {
                    let callee = self.special(object, name);
                    self.call(callee, arguments, dst, from);
                }
                let owner = self.native_type(object);
                let action = MemberUse::Invoke(arguments);
                (
                    self.member_result(owner, name, object, action, dst, from),
                    false,
                )
            }
        }
    }

    /// `key` finds an entry of a table or a sequence.
    pub(super) fn keyed(&mut self, key: u32, object: u32, from: u32) {
        let dst = self.void;
        let entries = if self.kind[object as usize] == Kind::Container {
            self.contents(object)
        } else {
            self.unknown
        };
        let none = Run::default();
        // A key's __eq__ can itself be a lookup. Keep its original input
        // and the current frame as the finite identity of the argument.
        // Each lookup still contributes its own table and observes its own key.
        let input = self.entry_keys.get(&key).copied().unwrap_or(key);
        debug_assert!(!self.entry_keys.contains_key(&input));
        let (met, new) = self.derive(Derived::Entries(input, from));
        if new {
            self.entry_keys.insert(met, input);
        }
        self.edge(entries, met, LOAD);
        let entry = self.pass(&[(Pass::Positional, met)]);
        let slots = [
            (self.words.hash, none),
            (self.words.index, none),
            (self.words.eq, entry),
        ];
        for (name, arguments) in slots {
            let row = Constraint::Slot {
                name,
                arguments,
                dst,
                from,
            };
            self.watch(key, row);
        }
    }

    pub(super) fn construct(&mut self, class: u32, arguments: Run, dst: u32, from: u32) -> Given {
        let instance = self.unique(Kind::Instance, class, NONE);
        self.add(dst, instance);
        let receiver = self.only(class);
        let mut rows = vec![(Pass::Positional, receiver)];
        // `__new__` found a class again: the class keeps all such arguments
        // as one value, so there is one such row for each class. The run
        // itself shows it, whatever built the run first.
        if self.constructed(arguments) {
            let joined = self.derive(Derived::Joined(class)).0;
            for at in arguments.range() {
                let value = self.arguments[at].1;
                self.edge(value, joined, CALL);
            }
            rows.push((Pass::Each, joined));
        } else {
            rows.extend_from_slice(&self.arguments[arguments.range()]);
        }
        let with_class = self.pass(&rows);
        let found = self.lookup(class, self.words.new);
        self.call(found, with_class, dst, from);
        let found = self.special(instance, self.words.init);
        let void = self.void;
        self.call(found, arguments, void, from);
        let found = self.special(instance, self.words.del);
        self.call(found, Run::default(), void, from);
        let found = self.special(class, self.words.call);
        self.call(found, arguments, dst, from)
    }

    /// Does the run start with one class, as `__new__` gets it?
    fn constructed(&self, arguments: Run) -> bool {
        let first = self.arguments[arguments.range()].first();
        first.is_some_and(|&(pass, value)| {
            pass == Pass::Positional && self.single_classes.contains(&value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::image::tests::Program;
    use super::*;

    #[test]
    fn deferred_names_share_storage_without_splicing_subscribers() {
        let mut links = watchers::Subscriptions::default();
        let mut listener = NONE;
        links.prepend(&mut listener, 41);
        assert_eq!(listener, 0);
        let [mut a, mut b] = [PendingNames::default(), PendingNames::default()];
        for name in 0..1025 {
            a.push(&mut links, name);
            b.push(&mut links, name + 1);
        }
        links.prepend(&mut listener, 42);
        for name in 0..1025 {
            assert_eq!(b.pop(&mut links), Some(name + 1));
            assert_eq!(a.pop(&mut links), Some(name));
        }
        assert_eq!(a.pop(&mut links), None);
        assert_eq!(b.pop(&mut links), None);
        assert_eq!(links.get(listener), (42, 0));
        assert_eq!(links.get(0), (41, NONE));
    }
    #[test]
    fn definite_class_deletion_before_first_read_uses_existing_bases() {
        for order in [WorkOrder::Newest, WorkOrder::Oldest] {
            let mut source = Program("pass");
            let mut s = Solver::new(&mut source, &[], SolveOptions { order, limit: None });
            s.settle();
            let mut class = || {
                let bases = s.value();
                let metas = s.value();
                let prepared = s.value();
                let object = s.object(Kind::Class, s.classes.len() as u32, NONE);
                s.classes.push(Class {
                    module: 0,
                    local: 0,
                    bases,
                    metas,
                    prepared,
                });
                (object, bases)
            };
            let (base, _) = class();
            let (child, bases) = class();
            let x = s.names.id("x");
            let y = s.names.id("y");
            for key in [(base, x), (base, y), (child, x), (child, y)] {
                s.definite.insert(key);
            }
            s.add(bases, base);
            s.settle();
            let first = s.lookup(child, x);
            assert!(!s.lookups.contains_key(&(child, y)));
            s.uncover(child, y);
            let second = s.lookups[&(child, y)];
            // The existing base runs its own lookup synchronously.
            assert!(s.lookups.contains_key(&(base, y)));
            assert!(!s.lookups.contains_key(&(base, x)));
            s.uncover_all(child);
            assert!(s.lookups.contains_key(&(base, x)));
            s.uncover_all(base);
            assert!(s.deferred_lookups.is_empty());
            let token = s.unique(Kind::Native, s.words.object, NONE);
            let cell = s.cell(base, y);
            s.add(cell, token);
            s.settle();
            assert!(s.sets.contains(s.root(second), token));
            assert!(!s.sets.contains(s.root(first), token));
        }
    }

    #[test]
    fn definite_class_lookups_release_once_in_request_order() {
        for order in [WorkOrder::Newest, WorkOrder::Oldest] {
            for escape_first in [false, true] {
                let mut source = Program("x=1\ny=2\nz=3\n");
                let members = [NativeMember::attribute(
                    "object",
                    "a",
                    NativeRead::Method("object"),
                )];
                let mut s = Solver::new(&mut source, &members, SolveOptions { order, limit: None });
                s.solve(&["__main__".into()]);
                let module = s
                    .modules
                    .iter()
                    .position(|m| s.names.text(m.name) == "__main__")
                    .unwrap();
                let bases = s.value();
                let metas = s.value();
                let prepared = s.value();
                let class = s.object(Kind::Class, s.classes.len() as u32, NONE);
                s.classes.push(Class {
                    module: module as u32,
                    local: 0,
                    bases,
                    metas,
                    prepared,
                });
                let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(|name| s.names.id(name));
                for name in [a, b, c, d] {
                    s.definite.insert((class, name));
                }
                let [first, second, third] = [a, b, c].map(|name| s.lookup(class, name));
                assert_eq!(s.watchers[bases as usize], NONE);
                s.uncover(class, b);
                s.uncover(class, b);
                if escape_first {
                    s.hold_cells(class);
                    s.uncover_all(class);
                } else {
                    s.uncover_all(class);
                    s.hold_cells(class);
                }
                s.uncover_all(class);
                let late = s.lookup(class, d);
                let inherited = s.lookup(class, e);
                assert!(s.deferred_lookups.is_empty());
                s.now = s.modules[module].region;
                s.site = 0;
                s.uncover(class, e);
                s.site = 1;
                s.uncover(class, e);
                s.site = NONE;
                s.now = NONE;
                s.resume_shared(inherited, |solver| solver.unlistable(ImportCause::Target));
                s.settle();
                for site in [0, 1] {
                    assert_eq!(
                        s.effects
                            .sites()
                            .any(|(at, cause)| at == Some((module as u32, site))
                                && cause == ImportCause::Target),
                        site == 0
                    );
                }

                // Subscription links are newest first.
                let mut link = s.watchers[bases as usize];
                for (name, dst) in [
                    (e, inherited),
                    (d, late),
                    (c, third),
                    (a, first),
                    (b, second),
                ] {
                    let (id, next) = s.links.get(link);
                    assert_eq!(
                        s.constraints.key(id),
                        (bases, Constraint::Inherit { name, dst })
                    );
                    link = next;
                }
                assert_eq!(link, NONE);
                let base = s.unique(Kind::Native, s.words.object, NONE);
                let qualified = s.member_name(NativeRead::Method(s.words.object), a);
                let method = s.unique(Kind::Native, qualified, NONE);
                assert!(!s.sets.contains(s.root(first), method));
                s.add(bases, base);
                s.settle();
                assert!(s.sets.contains(s.root(first), method));
                for dst in [second, third, late, inherited] {
                    assert!(s.sets.contains(s.root(dst), STAR));
                }
            }
        }
    }
}
