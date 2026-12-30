//! Class order, inherited attributes and special method resolution.

use super::*;

impl Solver<'_> {
    /// What `name` finds on `class` and its bases, before binding.
    pub(super) fn lookup(&mut self, class: u32, name: u32) -> u32 {
        if let Some(&value) = self.lookups.get(&(class, name)) {
            self.request(value);
            return value;
        }
        let value = self.value();
        self.lookups.insert((class, name), value);
        self.shared(value, |this| this.look(class, name, value));
        value
    }

    pub(super) fn look(&mut self, class: u32, name: u32, value: u32) {
        self.lookup_rows
            .entry(class)
            .or_default()
            .push((name, value));
        self.read(class, name, value);
        let key = (class, name);
        if !self.definite.contains(&key)
            || self.indefinite.contains(&key)
            || self.indefinite_all.contains(&class)
            || self.stored(class)
        {
            self.inherit(class, name, value);
        }
    }

    /// A search for any name can go past what the body of `class` binds.
    pub(super) fn uncover_all(&mut self, class: u32) {
        self.indefinite_all.insert(class);
        for (name, dst) in self.lookup_rows.get(&class).cloned().unwrap_or_default() {
            self.inherit(class, name, dst);
        }
    }

    pub(super) fn inherit(&mut self, class: u32, name: u32, dst: u32) {
        if self.inherited.insert((class, name)) {
            let bases = self.classes[self.a[class as usize] as usize].bases;
            self.shared(dst, |this| {
                this.watch(bases, Constraint::Inherit { name, dst });
            });
        }
    }

    /// What the type of `receiver` gives for `name`, bound to it. Every
    /// caller shares it, so it runs for no one frame.
    pub(super) fn special(&mut self, receiver: u32, name: u32) -> u32 {
        if let Some(&value) = self.bound_lookups.get(&(receiver, name)) {
            self.request(value);
            return value;
        }
        let value = self.value();
        self.bound_lookups.insert((receiver, name), value);
        let types = if self.kind[receiver as usize] == Kind::Class {
            self.classes[self.a[receiver as usize] as usize].metas
        } else {
            self.classes_of(receiver)
        };
        let row = Constraint::Meta {
            class: receiver,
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
        self.watch(
            callee,
            Constraint::Call {
                arguments,
                dst,
                from,
            },
        )
    }

    pub(super) fn pass(&mut self, rows: &[Argument]) -> Run {
        if let Some(&run) = self.runs.get(rows) {
            return run;
        }
        let run = Run {
            start: self.arguments.len() as u32,
            length: rows.len() as u32,
        };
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
                    self.native(self.words.operator, NONE, arguments, dst, from),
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
