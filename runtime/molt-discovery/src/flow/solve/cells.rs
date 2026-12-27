//! Allocation sites, namespace cells and their readers and writers.

use super::*;

impl Solver<'_> {
    pub(super) fn object(&mut self, kind: Kind, a: u32, b: u32) -> u32 {
        let next = self.kind.len();
        self.plain.resize(next / 64 + 1, 0);
        self.operand.resize(next / 64 + 1, 0);
        if matches!(
            kind,
            Kind::Module
                | Kind::Function
                | Kind::Container
                | Kind::Finder
                | Kind::Bound
                | Kind::Space
                | Kind::Instance
                | Kind::Class
        ) || kind == Kind::Native
            && (a == self.words.object
                || self.runtime_imports.contains_key(&a)
                // A projected constructor still calls a concrete allocator
                // delivered through a late inheritance edge.
                || self.parts.get(&a) == Some(&(self.words.object, self.words.new))
                || self.identity(a).is_some_and(|identity| {
                    import_callable(identity).is_some()
                        || matches!(
                            identity,
                            PythonIdentity::BUILTIN_GLOBALS
                                | PythonIdentity::BUILTIN_LOCALS
                                | PythonIdentity::BUILTIN_VARS
                        )
                }))
            || kind == Kind::Constant
                && matches!(
                    self.scalars[a as usize],
                    Scalar::Str(_) | Scalar::Int(PyInt::Small(_))
                )
        {
            self.operand[next / 64] |= 1 << (next % 64);
        }
        if !matches!(
            kind,
            Kind::Star | Kind::Function | Kind::Native | Kind::Instance
        ) {
            self.plain[next / 64] |= 1 << (next % 64);
        }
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
        self.cells.insert((object, name), value);
        self.cell_rows
            .push((name, value, self.object_cells[object as usize]));
        self.object_cells[object as usize] = self.cell_rows.len() as u32 - 1;
        if self.every[object as usize] != NONE {
            let every = self.every[object as usize];
            self.edge(value, every, LOAD);
        }
        if self.cells_held[object as usize] {
            self.hold_value(value);
        }
        if self.kind[object as usize] == Kind::Module {
            (self.globals_named.entry(name).or_default()).push((object, value));
            self.stored_through(object, name, value);
            self.published(object, name, value);
        }
        for target in self.star_targets.get(&object).cloned().unwrap_or_default() {
            self.star(value, name, target);
        }
        value
    }

    /// Code reads the binding, so a lazy import behind it runs.
    fn demand(&mut self, object: u32, name: u32) {
        if self.names_read.insert((object, name))
            && let Some(rows) = self.lazies.remove(&(object, name))
        {
            for row in rows {
                self.resolve(object, name, row);
            }
        }
    }

    pub(super) fn demand_all(&mut self, object: u32) {
        let rest = self.words.rest;
        if self.names_read.insert((object, rest)) {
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

    /// A name that the runtime itself binds in a module.
    fn published(&mut self, object: u32, name: u32, cell: u32) {
        let module = self.modules[self.a[object as usize] as usize].name;
        match canonical_import_identity(self.names.text(module)) {
            Some(PythonIdentity::BUILTINS_MODULE) => {
                if self.names.text(name) == spelling(sym::DUNDER_DEBUG) {
                    self.add(cell, ANY);
                } else if let Some(&(constant, _)) = self.natives.get(&(module, name)) {
                    // A callable, or a constant such as `NotImplemented`.
                    let object = if constant {
                        ANY
                    } else {
                        self.unique(Kind::Native, name, NONE)
                    };
                    self.add(cell, object);
                }
            }
            Some(PythonIdentity::SYS_MODULE)
                if canonical_member_identities(self.names.text(name))
                    .iter()
                    .any(|row| row.1 == PythonIdentity::SYS_MODULES) =>
            {
                let registry = self.registry;
                let space = self.unique(Kind::Space, registry, NONE);
                self.add(cell, space);
            }
            _ => {}
        }
    }

    /// One cell of a star import or of the globals of any frame.
    pub(super) fn star(&mut self, value: u32, name: u32, target: u32) {
        let slot = |symbol: &crate::symbol::Symbol| self.names.text(name) == spelling(*symbol);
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
        self.edge(src, cell, STORE);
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
                    self.edge(writes, location, STORE);
                }
                writes
            };
            self.edge(src, writes, STORE);
        }
        if object == self.every_globals
            || self.kind[object as usize] == Kind::Space
                && self.a[object as usize] == self.every_globals
        {
            self.every_writes.push((name, src));
            for module in 0..self.modules.len() {
                let object = self.modules[module].object;
                self.write(object, name, src);
            }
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
            for (_, value) in self.cell_values(object) {
                self.edge(value, every, LOAD);
            }
        }
        self.every[object as usize]
    }
}
