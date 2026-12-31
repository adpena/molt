//! Allocation sites, namespace cells and their readers and writers.

use super::*;

/// One write location per interned name. The read aggregate of arbitrary
/// globals also sees private writes, so it cannot serve as this source.
#[derive(Default)]
pub(super) struct GlobalWrites {
    pub(super) count: usize,
    pub(super) sources:
        indexmap::IndexMap<u32, u32, std::hash::BuildHasherDefault<crate::flow::IntHasher>>,
    observers: Vec<u32>,
    enumerated: bool,
    held: bool,
}

impl GlobalWrites {
    pub(super) fn bytes(&self) -> usize {
        // Payload capacities only. The ordered map also owns a hash index.
        self.sources.capacity() * size_of::<(u32, u32)>()
            + self.observers.capacity() * size_of::<u32>()
    }
}

enum Publisher {
    Builtins,
    System,
}

/// Ordered subscribers for a dense ID. Each key owns a circular list.
/// Appends change only its old tail link. A cursor stops on that old
/// tail even if delivery grows the list or relocates the columns.
#[derive(Default)]
pub(super) struct Registrations {
    tails: Vec<u32>,
    next: Vec<u32>,
    values: Vec<u32>,
}

struct RegistrationCursor {
    row: u32,
    last: u32,
}

impl RegistrationCursor {
    /// Copy the row before a callback can append more subscribers.
    fn next(&mut self, rows: &Registrations) -> Option<(usize, u32)> {
        if self.row == NONE {
            return None;
        }
        let i = self.row as usize;
        self.row = if self.row == self.last {
            NONE
        } else {
            rows.next[i]
        };
        Some((i, rows.values[i]))
    }
}

impl Registrations {
    fn push(&mut self, key: u32, value: u32) {
        let key = key as usize;
        if self.tails.len() <= key {
            self.tails.resize(key + 1, NONE);
        }
        let row = u32::try_from(self.next.len()).expect("registration index overflow");
        assert_ne!(row, NONE, "registration index exhausted");
        let prev = std::mem::replace(&mut self.tails[key], row);
        let head = if prev == NONE {
            row
        } else {
            std::mem::replace(&mut self.next[prev as usize], row)
        };
        self.next.push(head);
        self.values.push(value);
    }

    fn cursor(&self, key: u32) -> RegistrationCursor {
        let last = self.tails.get(key as usize).copied().unwrap_or(NONE);
        let row = if last == NONE {
            NONE
        } else {
            self.next[last as usize]
        };
        RegistrationCursor { row, last }
    }

    pub(super) fn bytes(&self) -> usize {
        (self.tails.capacity() + self.next.capacity() + self.values.capacity()) * size_of::<u32>()
    }
}

/// One row per materialized module cell. Only a store through unseen
/// code needs the owner column to check whether the module escaped.
#[derive(Default)]
pub(super) struct GlobalCells {
    by_name: Registrations,
    owners: Vec<u32>,
}

impl GlobalCells {
    fn push(&mut self, name: u32, owner: u32, cell: u32) {
        self.by_name.push(name, cell);
        self.owners.push(owner);
    }
    pub(super) fn bytes(&self) -> usize {
        self.by_name.bytes() + self.owners.capacity() * size_of::<u32>()
    }
}

#[derive(Clone, Copy)]
pub(super) enum GlobalStore {
    Frame(u32),
    Unseen(u32),
}

impl Solver<'_> {
    pub(super) fn project_store(&mut self, name: u32, store: GlobalStore) {
        let mut cursor = self.globals_named.by_name.cursor(name);
        while let Some((i, cell)) = cursor.next(&self.globals_named.by_name) {
            match store {
                GlobalStore::Frame(src) => {
                    self.edge(src, self.store_target(cell), STORE);
                }
                GlobalStore::Unseen(src) if self.stored(self.globals_named.owners[i]) => {
                    self.edge(src, cell, STORE);
                }
                GlobalStore::Unseen(_) => {}
            }
        }
    }

    pub(super) fn object(&mut self, kind: Kind, a: u32, b: u32) -> u32 {
        let next = self.kind.len();
        self.operand_masks
            .resize(next / 64 + 1, transfer::OperandMask::default());
        self.operand_masks[next / 64].register(next, kind, b);
        self.kind.push(kind);
        self.sorts.push(UNSORTED);
        self.a.push(a);
        self.b.push(b);
        self.held.push(false);
        self.cells_held.push(false);
        self.object_cells.push(NONE);
        self.every.push(NONE);
        self.kind.len() as u32 - 1
    }

    /// The one object of `kind` for `(a, b)`.
    pub(super) fn unique(&mut self, kind: Kind, a: u32, b: u32) -> u32 {
        if let Some(&object) = self.made.get(&(kind as u8, a, b)) {
            return object;
        }
        let object = self.object(kind, a, b);
        room(Table::Objects, &mut self.made, 1);
        self.made.insert((kind as u8, a, b), object);
        object
    }

    pub(super) fn only(&mut self, object: u32) -> u32 {
        if let Some(&value) = self.singles.get(&object) {
            return value;
        }
        let value = self.value();
        self.add(value, object);
        self.singles.insert(object, value);
        if self.kind[object as usize] == Kind::Class {
            self.single_classes.insert(value);
        }
        value
    }

    pub(super) fn cell(&mut self, object: u32, name: u32) -> u32 {
        self.location(object, name, None)
    }

    /// Register a namespace key at its binding's own value. The mapping is
    /// a second access path, not a second allocation or a copy constraint.
    pub(super) fn location(&mut self, object: u32, name: u32, binding: Option<u32>) -> u32 {
        // A bound method and its function share one namespace.
        let object = match self.kind[object as usize] {
            Kind::Bound | Kind::Space => self.a[object as usize],
            _ => object,
        };
        if let Some(&value) = self.cells.get(&(object, name)) {
            if let Some(binding) = binding {
                self.merge(value, binding);
            }
            return value;
        }
        let value = binding.unwrap_or_else(|| self.value());
        room(Table::Cells, &mut self.cells, 1);
        room(Table::Cells, &mut self.cell_rows, 1);
        self.cells.insert((object, name), value);
        self.cell_rows
            .push((name, value, self.object_cells[object as usize]));
        self.object_cells[object as usize] = self.cell_rows.len() as u32 - 1;
        if self.kind[object as usize] == Kind::Container && name != self.words.rest {
            self.publish_keyword(object, name, value);
        }
        if self.every[object as usize] != NONE {
            let every = self.every[object as usize];
            self.edge(value, every, LOAD);
        }
        if self.cells_held[object as usize] {
            self.hold_value(value);
        }
        if self.kind[object as usize] == Kind::Module {
            self.globals_named.push(name, object, value);
            self.stored_through(object, name, value);
            self.published(object, name, value);
            if let Some(&writes) = self.broadcasts.sources.get(&name) {
                self.edge(writes, self.store_target(value), STORE);
            }
            let module = self.a[object as usize];
            let mut cursor = self.star_targets.cursor(module);
            while let Some((_, target)) = cursor.next(&self.star_targets) {
                self.star(value, name, target);
            }
        }
        value
    }

    /// Lazy imports belong to module globals. Record reads even before
    /// the import is registered, but only for a possible binding owner.
    fn demand(&mut self, object: u32, name: u32) {
        room(Table::NamesRead, &mut self.names_read, 1);
        if self.kind[object as usize] == Kind::Module
            && self.names_read.insert((object, name))
            && let Some(rows) = self.lazies.remove(&(object, name))
        {
            for row in rows {
                self.resolve(object, name, row);
            }
        }
    }

    pub(super) fn demand_all(&mut self, object: u32) {
        room(Table::NamesRead, &mut self.names_read, 1);
        let rest = self.words.rest;
        if self.kind[object as usize] == Kind::Module && self.names_read.insert((object, rest)) {
            let names: Vec<u32> = self
                .lazies
                .keys()
                .filter(|row| row.0 == object)
                .map(|row| row.1)
                .collect();
            for name in names {
                self.demand(object, name);
            }
        }
    }

    pub(super) fn lazy(&mut self, globals: u32, binding: u32, row: Lazy) {
        assert_eq!(self.kind[globals as usize], Kind::Module);
        let rest = self.words.rest;
        if self.names_read.contains(&(globals, binding))
            || self.names_read.contains(&(globals, rest))
        {
            self.resolve(globals, binding, row);
        } else {
            self.lazies.entry((globals, binding)).or_default().push(row);
        }
    }

    pub(super) fn resolve(&mut self, object: u32, name: u32, row: Lazy) {
        let cell = self.cell(object, name);
        // The statement asks, whoever reads the name.
        let id = self.frame_module[row.from as usize];
        let region = self.modules[id as usize].region;
        let outer = std::mem::replace(&mut self.now, region);
        self.statement(id, row.at, |this| {
            this.import_statement(row, cell);
        });
        self.now = outer;
    }

    /// Creating a cell in a runtime namespace can itself reveal a binding.
    fn publisher(&self, object: u32) -> Option<Publisher> {
        let module = self.modules[self.a[object as usize] as usize].name;
        match canonical_import_identity(self.names.text(module)) {
            Some(PythonIdentity::BUILTINS_MODULE) => Some(Publisher::Builtins),
            Some(PythonIdentity::SYS_MODULE) => Some(Publisher::System),
            _ => None,
        }
    }

    fn published(&mut self, object: u32, name: u32, cell: u32) {
        // Runtime namespace publishers supply only named bindings.
        let Some(text) = self.names.spelling(name) else {
            return;
        };
        match self.publisher(object) {
            Some(Publisher::Builtins) => {
                if text == spelling(sym::DUNDER_DEBUG) {
                    self.add(cell, ANY);
                } else if let Some(binding) = self.published.get(&name) {
                    let object = match binding {
                        Published::Value => ANY,
                        Published::Callable => self.unique(Kind::Native, name, NONE),
                    };
                    self.add(cell, object);
                }
            }
            Some(Publisher::System)
                if canonical_member_identities(text)
                    .iter()
                    .any(|row| row.1 == PythonIdentity::SYS_MODULES) =>
            {
                let registry = self.registry;
                let space = self.unique(Kind::Space, registry, NONE);
                self.add(cell, space);
            }
            // The runtime stores it before any code runs. Later stores join.
            Some(Publisher::System) if text == molt_codegen_abi::NameId::Platform.as_str() => {
                if let Some(platform) = self.target_text(TargetProperty::SysPlatform) {
                    self.add(cell, platform);
                }
            }
            _ => {}
        }
    }

    /// The constant of a target fact, if the request names the target.
    pub(super) fn target_text(&mut self, property: TargetProperty) -> Option<u32> {
        let text = property.text(self.platform.as_deref()?)?.into();
        Some(self.scalar(Scalar::Str(text)))
    }

    /// One cell of a star import or of the globals of any frame.
    pub(super) fn star(&mut self, value: u32, name: u32, target: u32) {
        let slot =
            |symbol: &crate::symbol::Symbol| self.names.spelling(name) == Some(spelling(*symbol));
        if target == self.every_globals || !sym::IMPLICIT_MODULE.iter().any(slot) {
            let cell = self.cell(target, name);
            self.edge(value, cell, STORE);
        }
    }

    pub(super) fn read(&mut self, object: u32, name: u32, dst: u32) -> Given {
        self.demand(object, name);
        if self.annotation_names.contains(&name) {
            self.annotate(object);
        }
        let cell = self.cell(object, name);
        let rest = self.cell(object, self.words.rest);
        if object == self.every_globals || object == self.every_locals {
            self.edge(cell, self.held_values, LOAD);
            self.edge(rest, self.held_values, LOAD);
            self.open(dst)
        } else {
            self.edge(cell, dst, LOAD);
            self.edge(rest, dst, LOAD)
        }
    }

    /// A reader asks for the annotations of `object`.
    pub(super) fn annotate(&mut self, object: u32) {
        let a = self.a[object as usize] as usize;
        let region = match self.kind[object as usize] {
            Kind::Module => self.modules[a].region + extent::MODULE_ANNOTATIONS,
            Kind::Function => {
                let (module, extent, local) = self.function(a as u32);
                let function = &extent.functions[local];
                self.modules[module as usize].region + function.annotations
            }
            Kind::Class => {
                let row = &self.classes[a];
                let module = &self.modules[row.module as usize];
                module.region + module.extent.classes[row.local as usize].annotations
            }
            _ => return,
        };
        self.enter(region);
    }

    pub(super) fn write(&mut self, object: u32, name: u32, src: u32) {
        let cell = self.cell(object, name);
        self.edge(src, self.store_target(cell), STORE);
        let owner = if self.kind[object as usize] == Kind::Space {
            self.a[object as usize]
        } else {
            object
        };
        if owner == self.every_locals {
            let writes = if let Some(&writes) = self.local_writes.get(&name) {
                writes
            } else {
                let writes = self.value();
                self.local_writes.insert(name, writes);
                let targets = if name == self.words.rest {
                    self.local_targets.values().flatten().copied().collect()
                } else {
                    self.local_targets.get(&name).cloned().unwrap_or_default()
                };
                for location in targets {
                    self.edge(writes, self.store_target(location), STORE);
                }
                writes
            };
            self.edge(src, writes, STORE);
        }
        if owner == self.every_globals {
            self.broadcast(name, src);
        }
    }

    /// Every store counts, but only the first needs to find destinations.
    /// Subsequent inputs, including values that grow later, share its edges.
    fn broadcast(&mut self, name: u32, src: u32) {
        self.broadcasts.count += 1;
        if let Some(&writes) = self.broadcasts.sources.get(&name) {
            self.edge(src, writes, STORE);
            return;
        }
        let writes = self.value();
        self.broadcasts.sources.insert(name, writes);
        self.edge(src, writes, STORE);
        self.project_store(name, GlobalStore::Frame(writes));
        if self.broadcasts.enumerated {
            self.edge(writes, self.held_values, LOAD);
        }
        if name == self.words.rest {
            // Sealing tests the wildcard directly in every module.
            for i in 0..self.modules.len() {
                self.cell(self.modules[i].object, name);
            }
        } else {
            for i in 0..self.broadcasts.observers.len() {
                self.cell(self.broadcasts.observers[i], name);
            }
        }
    }

    fn observe_global_writes(&mut self, object: u32) {
        if self.broadcasts.observers.contains(&object) {
            return;
        }
        self.broadcasts.observers.push(object);
        for index in 0..self.broadcasts.sources.len() {
            let (&name, _) = self.broadcasts.sources.get_index(index).unwrap();
            self.cell(object, name);
        }
    }

    /// A held cell is open and can also receive stores from unseen code.
    /// One held module suffices for the common sink. A private importer
    /// observes the particular module that exports to it.
    pub(super) fn observe_held_globals(&mut self, object: u32) {
        if !std::mem::replace(&mut self.broadcasts.held, true) {
            self.observe_global_writes(object);
            return;
        }
        let mut targets = self.star_targets.cursor(self.a[object as usize]);
        while let Some((_, target)) = targets.next(&self.star_targets) {
            if target != self.every_globals && !self.stored(target) {
                self.observe_global_writes(object);
                break;
            }
        }
    }

    pub(super) fn project_globals(&mut self, object: u32, target: u32) {
        if target == self.every_globals {
            if self.publisher(object).is_some() {
                self.observe_global_writes(object);
            }
            if self.broadcasts.sources.contains_key(&self.words.rest) {
                self.cell(object, self.words.rest);
            }
        } else if self.stored(object) && !self.stored(target) {
            self.observe_global_writes(object);
        }
        self.star_targets.push(self.a[object as usize], target);
        for (name, value) in self.cell_values(object) {
            self.star(value, name, target);
        }
    }

    pub(super) fn cell_values(&self, object: u32) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let mut at = self.object_cells[object as usize];
        while at != NONE {
            let (name, value, next) = self.cell_rows[at as usize];
            out.push((name, value));
            at = next;
        }
        out
    }

    /// Every access to a container sees the same contents, including finite
    /// names, calls and future stores. A mapping can also carry unseen keys.
    pub(super) fn contents(&mut self, object: u32) -> u32 {
        let members = self.members_of(object);
        self.edge(members, self.held_values, LOAD);
        if self.kind[object as usize] != Kind::Container {
            return self.only(STAR);
        }
        members
    }

    /// Enumeration visits every member, including later stores. Class
    /// construction invokes the naming protocol on each descriptor.
    pub(super) fn members_of(&mut self, object: u32) -> u32 {
        let object = match self.kind[object as usize] {
            Kind::Bound | Kind::Space => self.a[object as usize],
            _ => object,
        };
        self.demand_all(object);
        self.annotate(object);
        if self.every[object as usize] == NONE {
            // A container exposes all its entries to iteration and indexing.
            let every = match self.kind[object as usize] {
                Kind::Class => self.value(),
                Kind::Container => self.cell(object, self.words.rest),
                _ => self.held_values,
            };
            self.every[object as usize] = every;
            // All module enumerations use the same sink. No module owns a
            // synthetic cell merely because its enumeration happened first.
            if self.kind[object as usize] == Kind::Module
                && !std::mem::replace(&mut self.broadcasts.enumerated, true)
            {
                for i in 0..self.broadcasts.sources.len() {
                    let writes = self.broadcasts.sources[i];
                    self.edge(writes, every, LOAD);
                }
            }
            for (_, value) in self.cell_values(object) {
                self.edge(value, every, LOAD);
            }
        }
        self.every[object as usize]
    }
}

#[cfg(test)]
mod global_tests {
    use super::super::image::tests::Program;
    use super::*;

    #[test]
    fn empty_key_and_aggregate_have_separate_readers() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let space = s.registry;
            let empty = s.names.id("");
            let other = s.names.id("other");
            let rest = s.words.rest;
            assert_eq!(s.names.find(""), Some(empty));
            assert_eq!(s.names.spelling(rest), None);
            assert_eq!(s.names.text(empty), "");
            let exact = s.value();
            let unrelated = s.value();
            s.read(space, empty, exact);
            s.read(space, other, unrelated);
            let item = s.scalar(Scalar::Str("exact".into()));
            let src = s.only(item);
            s.write(space, empty, src);
            s.settle();
            assert!(s.sets.contains(s.root(exact), item));
            assert!(!s.sets.contains(s.root(unrelated), item));
            let wildcard = s.scalar(Scalar::Str("any".into()));
            let src = s.only(wildcard);
            s.write(space, rest, src);
            s.settle();
            for dst in [exact, unrelated] {
                assert!(s.sets.contains(s.root(dst), wildcard));
            }
            assert!(!s.sets.contains(s.root(unrelated), item));
            let named = s.cells[&(space, empty)];
            let aggregate = s.cells[&(space, rest)];
            assert_ne!(s.origin(named), s.origin(aggregate));
        }
    }

    #[test]
    fn enumeration_observes_frame_writes_without_choosing_a_module_to_own_them() {
        let mut images = Vec::new();
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for reverse in [false, true] {
                let mut sources = Program("");
                let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                s.solve(&["__main__".into(), "bisect".into()]);
                let mut owners: Vec<_> = s
                    .modules
                    .iter()
                    .map(|m| m.object)
                    .filter(|&o| o != s.builtins)
                    .collect();
                assert_eq!(owners.len(), 2);
                if reverse {
                    owners.reverse();
                }
                let space = s.any_frame(true);
                let first = s.names.id("first_field");
                let second = s.names.id("second_field");
                let a = s.scalar(Scalar::Str("before".into()));
                let b = s.scalar(Scalar::Str("after".into()));
                let before = s.only(a);
                let after = s.only(b);
                s.write(space, first, before);
                s.members_of(owners[0]);
                // Check before any queued escape could deliver the same values.
                assert!(s.sets.contains(s.root(s.held_values), a));
                s.write(space, second, after);
                assert!(s.sets.contains(s.root(s.held_values), b));
                s.members_of(owners[1]);
                s.settle();
                for item in [a, b] {
                    assert!(s.sets.contains(s.root(s.held_values), item));
                }
                for owner in owners {
                    assert!(!s.stored(owner));
                    for name in [first, second] {
                        assert!(!s.cells.contains_key(&(owner, name)));
                    }
                }
                let fp = s.fingerprint();
                assert_eq!(fp.unkeyed, 0);
                images.push(fp);
            }
        }
        assert!(images.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn registration_snapshot_stops_before_reentrant_appends() {
        let mut r = Registrations::default();
        let mut absent = r.cursor(8);
        assert!(absent.next(&r).is_none());
        assert_eq!(r.bytes(), 0);
        r.push(8, 17);
        let mut single = r.cursor(8);
        r.push(3, 41);
        r.push(8, 21);
        let mut pair = r.cursor(8);
        assert_eq!(pair.next(&r), Some((0, 17)));
        for i in 1..=64 {
            r.push(i, 50 + i);
        }
        assert_eq!(single.next(&r), Some((0, 17)));
        assert!(single.next(&r).is_none());
        assert_eq!(pair.next(&r), Some((2, 21)));
        assert!(pair.next(&r).is_none());
        let mut latest = r.cursor(8);
        let values = std::iter::from_fn(|| latest.next(&r).map(|(_, v)| v)).collect::<Vec<_>>();
        assert_eq!(values, [17, 21, 58]);
    }

    #[test]
    fn a_late_publisher_replays_earlier_names_before_any_direct_read() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            s.solve(&["__main__".into()]);
            let all = s.any_frame(true);
            let name = s.names.id("modules");
            let system = s.names.id("sys");
            let marker = s.scalar(Scalar::Str("from_frame".into()));
            let input = s.only(marker);
            s.write(all, name, input);
            s.settle();
            assert!(s.modules.iter().all(|m| m.name != system));
            let id = s.import_for(system, Some(Use::Root)).module().unwrap();
            let module = s.modules[id as usize].object;
            s.settle();
            let published = s.cells[&(module, name)];
            let aggregate = s.cells[&(s.every_globals, name)];
            let registry = s.made[&(Kind::Space as u8, s.registry, NONE)];
            for cell in [published, aggregate] {
                let root = s.root(cell);
                assert!(s.sets.contains(root, marker));
                assert!(s.sets.contains(root, registry));
            }
        }
    }

    #[test]
    fn a_late_module_receives_package_wildcard_and_writes_without_private_backflow() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let members = [NativeMember::callable("__import__")];
            let mut s = Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
            s.solve(&["__main__".into()]);
            let all = s.any_frame(true);
            let exporter = s
                .modules
                .iter()
                .find(|m| s.names.text(m.name) == "__main__")
                .unwrap()
                .object;
            let name = s.names.id("__import__");
            let alpha = s.scalar(Scalar::Str("common".into()));
            let beta = s.scalar(Scalar::Str("private".into()));
            let value = s.only(alpha);
            let private = s.only(beta);
            s.write(all, name, value);
            s.write(all, name, value);
            s.write(all, s.words.package, value);
            s.write(all, s.words.rest, value);
            s.write(exporter, name, private);
            let late = s.names.id("bisect");
            let id = s.import_for(late, Some(Use::Root)).module().unwrap();
            let module = s.modules[id as usize].object;
            s.settle();
            let union = s.cells[&(s.every_globals, name)];
            assert!(s.sets.contains(s.root(union), beta));
            let published = s.cells[&(s.builtins, name)];
            let native = s.unique(Kind::Native, name, NONE);
            assert!(s.sets.contains(s.root(published), native));
            assert!(s.sets.contains(s.root(union), native));
            assert!(!s.cells.contains_key(&(module, name)));
            let requested = s.cell(module, name);
            s.settle();
            for cell in [
                requested,
                s.cells[&(module, s.words.rest)],
                s.cells[&(module, s.words.package)],
            ] {
                let root = s.root(cell);
                assert!(s.sets.contains(root, alpha));
                assert!(!s.sets.contains(root, beta));
                assert!(!s.sets.contains(root, native));
            }
            let image = s.seal().unwrap();
            assert_eq!(image.row().every_stores, 4);
            assert!(
                image
                    .modules()
                    .all(|m| image.any_name_stored(m) && !image.closed(m))
            );
        }
    }
}
