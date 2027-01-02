//! Escape, frame visibility and native behavior for unseen code.

use super::*;

/// Only declarations can add a named activation to an open receiver.
/// An absent row still has the full unknown effect on direct access.
#[derive(Default)]
pub(super) struct Members {
    rows: IntMap<(u32, u32), NativeRead<u32>>,
    // Admission precedes source loading. This column never grows with the
    // program's identifiers. A spelling may be both a type and a selector.
    roles: Vec<u8>,
}

impl Members {
    const TYPE: u8 = 1;
    const METHOD: u8 = 2;
    const DESCRIPTOR: u8 = 4;

    pub(super) fn declare(
        &mut self,
        owner: u32,
        name: u32,
        read: NativeRead<u32>,
    ) -> Result<(), (u32, u32)> {
        let old = self.rows.entry((owner, name)).or_insert(read);
        if *old != read {
            return Err((owner, name));
        }
        let last = owner.max(name) as usize;
        if self.roles.len() <= last {
            self.roles.resize(last + 1, 0);
        }
        self.roles[owner as usize] |= Self::TYPE;
        self.roles[name as usize] |= match read {
            NativeRead::Method(_) => Self::METHOD,
            NativeRead::Descriptor(_) => Self::DESCRIPTOR,
        };
        Ok(())
    }

    fn has(&self, id: u32, mask: u8) -> bool {
        self.roles
            .get(id as usize)
            .is_some_and(|bits| bits & mask != 0)
    }

    pub(super) fn is_type(&self, id: u32) -> bool {
        self.has(id, Self::TYPE)
    }

    fn can_activate(&self, name: u32, demand: NativeDemand) -> bool {
        let modes = match demand {
            NativeDemand::Attribute => Self::DESCRIPTOR,
            NativeDemand::Slot => Self::METHOD | Self::DESCRIPTOR,
        };
        self.has(name, modes)
    }

    pub(super) fn get(&self, owner: u32, name: u32) -> Option<NativeRead<u32>> {
        self.rows.get(&(owner, name)).copied()
    }
}

impl Solver<'_> {
    /// Unseen code can store to a cell of `object`.
    pub(super) fn stored(&self, object: u32) -> bool {
        self.cells_held[object as usize]
    }

    /// Unseen code reads the cell `value` of `object`, and stores to it.
    pub(super) fn hold_value(&mut self, value: u32) {
        self.open(self.store_target(value));
        let held = self.held_values;
        self.edge(value, held, COPY);
    }

    pub(super) fn hold_cells(&mut self, object: u32) {
        if std::mem::replace(&mut self.cells_held[object as usize], true) {
            return;
        }
        if self.kind[object as usize] == Kind::Module {
            self.observe_held_globals(object);
        }
        if self.kind[object as usize] == Kind::Container
            && let Some(&unknown) = self.derived.get(&Derived::UnknownEntry(object))
        {
            self.open(unknown);
        }
        self.demand_all(object);
        self.reorder(object);
        if object == self.every_locals {
            for location in self
                .local_targets
                .values()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
            {
                self.hold_value(location);
            }
        }
        if object == self.every_globals {
            for module in 0..self.modules.len() {
                let object = self.modules[module].object;
                self.hold_cells(object);
            }
        }
        self.cell(object, self.words.rest);
        for (name, value) in self.cell_values(object) {
            self.hold_value(value);
            self.stored_through(object, name, value);
        }
        if self.kind[object as usize] == Kind::Class {
            self.release_lookups(object);
        }
    }

    /// The open value can be this module, so a store through it is one here.
    pub(super) fn stored_through(&mut self, object: u32, name: u32, value: u32) {
        if self.kind[object as usize] == Kind::Module
            && self.cells_held[object as usize]
            && let Some(&store) = self.derived.get(&Derived::Store(name))
        {
            self.shared(store, |this| {
                this.edge(store, value, STORE);
            });
        }
    }

    /// Store `src` to `name` of each object that unseen code holds.
    pub(super) fn store(&mut self, name: u32, src: u32) {
        let store = self.memo(Derived::Store(name), |this, store| {
            this.project_store(name, super::cells::GlobalStore::Unseen(store));
        });
        self.edge(src, store, STORE);
    }

    /// Give `object` to unseen code. What unseen code then does with it has
    /// no site, so it never runs under the operation that gave the object.
    pub(super) fn give(&mut self, object: u32) {
        self.add(self.held_values, object);
    }

    /// Unseen code can call, read and write `object`. Only the sink of the
    /// held values runs this.
    pub(super) fn hold(&mut self, object: u32) {
        if std::mem::replace(&mut self.held[object as usize], true) {
            return;
        }
        let (a, b) = (self.a[object as usize], self.b[object as usize]);
        let held = self.held_values;
        let kind = self.kind[object as usize];
        if !self.natives.rows.is_empty()
            && !matches!(
                kind,
                Kind::Star | Kind::Any | Kind::Constant | Kind::Text | Kind::Instance
            )
        {
            let owner = self.native_type(object);
            if self.native_dispatch.publish(OriginId(owner)) {
                self.expose_members();
            }
        }
        match kind {
            Kind::Star | Kind::Any | Kind::Finder | Kind::Constant | Kind::Text => {}
            Kind::Module => {
                self.annotate(object);
                self.hold_cells(object);
                let classes = self.classes_of(object);
                self.edge(classes, held, COPY);
            }
            Kind::Container | Kind::Names => self.hold_cells(object),
            Kind::Super => {
                self.edge(a, held, COPY);
                self.edge(b, held, COPY);
            }
            Kind::Space => {
                self.hold_cells(a);
            }
            Kind::Native => {
                self.reach(a);
                if b != NONE {
                    self.give(b);
                }
            }
            Kind::Bound => {
                self.give(a);
                self.edge(b, held, COPY);
            }
            Kind::Function => {
                self.hold_cells(object);
                let (module, extent, local) = self.function(a);
                let function = &extent.functions[local];
                let base = self.modules[module as usize].value;
                self.annotate(object);
                for &(_, value) in &function.defaults {
                    self.edge(base + value, held, COPY);
                }
                let result = self.result(module, function);
                self.edge(result, held, COPY);
                for &(_, value) in &function.parameters {
                    self.open(base + value);
                }
                if function.star.1 != NONE {
                    let pack = self.modules[module as usize].object + 1 + function.star.1;
                    let head = self.derive(Derived::PackHead(pack)).0;
                    self.open(head);
                    self.empty_pack(pack);
                }
                for (_, pack) in [function.star, function.mapping] {
                    if pack != NONE {
                        let object = self.modules[module as usize].object + 1 + pack;
                        self.give(object);
                    }
                }
                let region = self.modules[module as usize].region + function.region;
                self.enter(region);
            }
            Kind::Class => {
                self.hold_cells(object);
                let (bases, metas) = {
                    let class = &self.classes[a as usize];
                    (class.bases, class.metas)
                };
                self.edge(bases, held, COPY);
                self.edge(metas, held, COPY);
                let star = self.only(STAR);
                let arguments = self.pass(&[(Pass::Star, star), (Pass::Mapping, star)]);
                let module = self.classes[a as usize].module;
                let from = self.modules[module as usize].frame;
                self.annotate(object);
                self.construct(object, arguments, held, from);
            }
            Kind::Instance => {
                self.hold_cells(object);
                let classes = self.classes_of(object);
                self.edge(classes, held, COPY);
            }
        }
    }

    /// What `type(object)` can be, for an object that can change its class.
    pub(super) fn classes_of(&mut self, object: u32) -> u32 {
        let (classes, new) = self.derive(Derived::Classes(object));
        if new && self.kind[object as usize] == Kind::Instance {
            let class = self.a[object as usize];
            self.add(classes, class);
        }
        classes
    }

    /// An opaque receiver can be any held object. A late receiver must
    /// contribute the same native obligations as an early one. Join by
    /// native owner, never by escaped object or by source-site cross product.
    pub(super) fn demand_native(&mut self, name: u32, demand: NativeDemand) {
        // The incidence join adds only provider-confirmed activations.
        // Missing evidence has already left the ordinary result open.
        if !self.natives.can_activate(name, demand) {
            return;
        }
        if self.native_dispatch.demand((name, demand)) {
            self.expose_members();
        }
    }

    fn expose_members(&mut self) {
        // Freeze both frontiers before reach() can request another import.
        for delta in self.native_dispatch.take_delta() {
            for index in delta.candidates {
                let OriginId(owner) = *self.native_dispatch.candidate(index);
                for at in delta.demands.clone() {
                    let (name, demand) = *self.native_dispatch.usage(at);
                    self.expose_member(owner, name, demand);
                }
            }
        }
    }

    fn expose_member(&mut self, owner: u32, name: u32, demand: NativeDemand) {
        self.each_member(owner, name, |this, read| {
            let Some(read) = read else {
                return;
            };
            if matches!(read, NativeRead::Method(_)) && demand == NativeDemand::Attribute {
                return;
            }
            let native = this.member_name(read, name);
            this.reach(native);
            this.report.unmodelled.insert(native);
        });
    }

    /// A union is a query over its alternatives, never a synthetic class
    /// populated by the last table row. Visit distinct definitions once, in
    /// domain order. A missing alternative keeps the open effect.
    fn each_member(
        &mut self,
        owner: u32,
        name: u32,
        mut visit: impl FnMut(&mut Self, Option<NativeRead<u32>>),
    ) {
        // No alternative can contribute a declaration for this spelling.
        // Preserve the one unknown visit, including for unions.
        if !self.natives.can_activate(name, NativeDemand::Slot) {
            visit(self, None);
        } else if owner == self.words.result {
            let containers = [
                self.words.list,
                self.words.dict,
                self.words.set_,
                self.words.tuple,
            ];
            self.visit_union(containers, name, false, visit);
        } else if owner == self.words.constant {
            // ANY also represents values outside the source scalar domain.
            self.visit_union(self.scalar_owners, name, true, visit);
        } else {
            let row = self.natives.get(owner, name);
            visit(self, row);
        }
    }

    fn visit_union<const N: usize>(
        &mut self,
        owners: [u32; N],
        name: u32,
        mut unknown: bool,
        mut visit: impl FnMut(&mut Self, Option<NativeRead<u32>>),
    ) {
        let mut seen = [None; N];
        for (index, ty) in owners.into_iter().enumerate() {
            let row = self.natives.get(ty, name);
            if row.is_none() {
                unknown = true;
            } else if !seen[..index].contains(&row) {
                seen[index] = row;
                visit(self, row);
            }
        }
        if unknown {
            visit(self, None);
        }
    }

    pub(super) fn store_native(&mut self, object: u32, name: u32, src: u32, from: u32) {
        let owner = self.native_type(object);
        self.each_member(owner, name, |this, read| {
            if matches!(read, Some(NativeRead::Method(_))) {
                return;
            }
            let arguments = this.pass(&[(Pass::Positional, src)]);
            if let Some(read) = read {
                let native = this.member_name(read, name);
                this.native(native, object, arguments, this.void, from);
            } else {
                this.open_operation(OpenOperation::Unmodelled, object, arguments, this.void);
            }
        });
    }

    fn observe_native(&mut self, native: u32) {
        if let Some(observed) = &mut self.observed {
            observed.insert(native);
        }
    }

    /// Report a diagnostic spelling once, without attributing native
    /// identity, body lookup or loader roots to it. Each execution can
    /// still have a new reader, destination, receiver or argument run.
    pub(super) fn open_operation(
        &mut self,
        kind: OpenOperation,
        receiver: u32,
        arguments: Run,
        dst: u32,
    ) -> Given {
        let flag = 1u8 << (kind as u8);
        if self.reported_operations & flag == 0 {
            self.reported_operations |= flag;
            self.report.unmodelled.insert(kind.label(&self.words));
        }
        if self.observed.is_some() {
            self.observe_native(kind.label(&self.words));
        }
        self.all_effects(super::ExposureCause::Open(kind), receiver, arguments, dst);
        Given::to(dst)
    }

    /// The modules that the runtime loads for `native` are live.
    pub(super) fn reach(&mut self, native: u32) {
        self.observe_native(native);
        let (roots, reduction) = match self.runtime_imports.get(&native) {
            Some(Loader::Active | Loader::Unrooted) => return,
            Some(&Loader::Pending(roots)) => (roots, None),
            None => {
                let symbol = self.names.text(native);
                (
                    RuntimeRoot::imported_by(symbol),
                    RuntimeCallable::reduction_of(symbol),
                )
            }
        };
        // Mark active before resolving. A provider may request this entry.
        let state = if roots.is_empty() {
            Loader::Unrooted
        } else {
            Loader::Active
        };
        self.runtime_imports.insert(native, state);
        if let Some(row) = reduction {
            let entry = self.names.id(row.symbol);
            self.reductions.push(entry);
        }
        let outer = std::mem::replace(&mut self.rooted, native);
        for root in roots {
            let name = self.names.id(root.name());
            if !self.require_root(name, Use::Native) {
                break;
            }
        }
        self.rooted = outer;
        self.reduce_made();
    }

    /// The reduction of an object calls the reduction of its own type. So a
    /// program that reduces an object can call the reduction of each object
    /// that it makes, and that one can import a module.
    fn reduce_made(&mut self) {
        let reduces = |method| matches!(self.runtime_imports.get(method), Some(Loader::Active));
        if self.reductions.is_empty() || !self.rooted_methods.values().any(reduces) {
            return;
        }
        for entry in std::mem::take(&mut self.reductions) {
            self.reach(entry);
        }
    }

    /// A native operation runs. Without a body it is open: unseen code gets
    /// the receiver and the arguments, and the result is `STAR`. Every
    /// operation that this file does not know ends here.
    pub(super) fn native(
        &mut self,
        native: u32,
        receiver: u32,
        arguments: Run,
        dst: u32,
        from: u32,
    ) -> Given {
        self.reach(native);
        if self.body(native, receiver, arguments, dst, from) {
            return Given::to(dst);
        }
        self.apply_native_effect(native, receiver, arguments, dst, from);
        Given::to(dst)
    }

    pub(super) fn identity(&mut self, native: u32) -> Option<PythonIdentity> {
        let text = self.names.text(native);
        *self.identities.entry(native).or_insert_with(|| {
            intrinsic_callable_identity(text).or_else(|| {
                canonical_member_identities(text)
                    .iter()
                    .find(|row| row.0 == PythonIdentity::BUILTINS_MODULE)
                    .map(|row| row.1)
            })
        })
    }

    /// The operations whose effect is a fact of the solver's own state: the
    /// names of the caller, the module registry, imports, and lookups in
    /// both. Each is named by its catalog identity.
    pub(super) fn body(
        &mut self,
        native: u32,
        receiver: u32,
        arguments: Run,
        dst: u32,
        from: u32,
    ) -> bool {
        let rows = &self.arguments[arguments.range()];
        if let Some(&(read, member)) = self.parts.get(&native)
            && receiver != NONE
        {
            if matches!(read, NativeRead::Descriptor(_)) {
                return rows.is_empty() && self.fact(receiver, member, dst);
            }
            return match self.kind[receiver as usize] {
                // A constant has no cells. The result of its method is a
                // constant or a new container. An open method also calls the
                // arguments. What they reach can be in a container, so then
                // the result of this operation can be the open one too. The
                // container that all operations share stays closed.
                Kind::Constant | Kind::Text | Kind::Any => {
                    let made = self.unique(Kind::Container, self.words.result, native);
                    let cell = self.cell(made, self.words.rest);
                    self.add(cell, ANY);
                    self.add(dst, ANY);
                    self.add(dst, made);
                    let held = self.held_values;
                    for at in arguments.range() {
                        let (_, value) = self.arguments[at];
                        self.edge(value, held, CALL);
                        self.watch(value, Constraint::Reached { dst });
                    }
                    true
                }
                Kind::Space | Kind::Container
                    if self.native_type(receiver) == self.words.dict
                        && rows.iter().all(|row| row.0 == Pass::Positional) =>
                {
                    let lookup = DictLookup::from_source(self.names.text(member));
                    let (Some(lookup), Some(&(_, key))) = (lookup, rows.first()) else {
                        return false;
                    };
                    let default = rows.get(1).map(|row| row.1);
                    let table = self.only(receiver);
                    self.watch(table, Constraint::Item { key, dst, from });
                    if let Some(default) = default {
                        self.edge(default, dst, CALL);
                    }
                    match lookup {
                        DictLookup::Get => {
                            let none = self.scalar(Scalar::None);
                            self.add(dst, none);
                        }
                        DictLookup::Pop => {
                            self.watch(table, Constraint::DeleteItem { key, from });
                        }
                        DictLookup::Setdefault => {
                            if let Some(src) = default {
                                self.watch(table, Constraint::SetItem { key, src, from });
                            }
                        }
                    }
                    true
                }
                _ => false,
            };
        }
        let Some(identity) = self.identity(native) else {
            return false;
        };
        if receiver == NONE
            && let Some(finder) = Acquisition::of(identity)
        {
            return self.find_native(finder, arguments, dst).reaches(dst);
        }
        if let Some(signature) = import_callable(identity) {
            self.import_call(signature, NONE, arguments, dst, from, Some(native));
            return true;
        }
        let rows = &self.arguments[arguments.range()];
        if rows.is_empty()
            && let Some(property) = intrinsic_target_property(identity)
            && let Some(text) = self.target_text(property)
        {
            self.add(dst, text);
            return true;
        }
        let rows = &self.arguments[arguments.range()];
        match identity {
            PythonIdentity::BUILTIN_GETATTR
            | PythonIdentity::BUILTIN_HASATTR
            | PythonIdentity::BUILTIN_SETATTR
            | PythonIdentity::BUILTIN_DELATTR => {
                // Project each finite name onto the ordinary attribute
                // transfer. An open name can coexist with those constants.
                // Keep the native effect for descriptors and open names.
                if let [
                    (Pass::Positional, target),
                    (Pass::Positional, key),
                    rest @ ..,
                ] = rows
                {
                    use PythonIdentity as Id;
                    let (key, target) = (*key, *target);
                    let access = match (identity, rest) {
                        (Id::BUILTIN_GETATTR, []) => MemberAccess::Read(dst),
                        (Id::BUILTIN_GETATTR, [(Pass::Positional, default)]) => {
                            self.edge(*default, dst, COPY);
                            MemberAccess::Read(dst)
                        }
                        // The truth of the result can run unseen code.
                        (Id::BUILTIN_HASATTR, []) => MemberAccess::Read(self.held_values),
                        (Id::BUILTIN_SETATTR, [(Pass::Positional, src)]) => {
                            MemberAccess::Store(*src)
                        }
                        (Id::BUILTIN_DELATTR, []) => MemberAccess::Delete,
                        _ => return false,
                    };
                    self.watch(
                        key,
                        Constraint::Member {
                            target,
                            access,
                            from,
                        },
                    );
                }
                false
            }
            // A shared computation runs in the frame of any caller.
            PythonIdentity::BUILTIN_GLOBALS if from == NONE => {
                let names = self.any_frame(true);
                self.add(dst, names);
                true
            }
            PythonIdentity::BUILTIN_VARS if matches!(rows, [(Pass::Positional, _)]) => {
                self.watch(
                    rows[0].1,
                    Constraint::Attribute {
                        name: self.dict_name,
                        dst,
                        from,
                    },
                );
                true
            }
            PythonIdentity::BUILTIN_LOCALS
            | PythonIdentity::BUILTIN_VARS
            | PythonIdentity::BUILTIN_DIR
                if rows.is_empty() && from == NONE =>
            {
                let names = self.any_frame(false);
                self.add(dst, names);
                true
            }
            PythonIdentity::BUILTIN_SUPER if rows.is_empty() && from == NONE => {
                self.open(dst);
                true
            }
            PythonIdentity::BUILTIN_GLOBALS => {
                let module = self.frame_module[from as usize];
                let module = self.modules[module as usize].object;
                let space = self.unique(Kind::Space, module, NONE);
                self.add(dst, space);
                true
            }
            PythonIdentity::BUILTIN_LOCALS
            | PythonIdentity::BUILTIN_VARS
            | PythonIdentity::BUILTIN_DIR
                if rows.is_empty() =>
            {
                let names = self.names_of(from);
                self.add(dst, names);
                true
            }
            PythonIdentity::BUILTIN_SUPER if rows.is_empty() => {
                let row = self.frame(from);
                let base = self.modules[self.frame_module[from as usize] as usize].value;
                let (cell, function) = (row.class_cell, row.function);
                let first = (function != NONE)
                    .then(|| {
                        let module = self.frame_module[from as usize];
                        let row = &self.modules[module as usize].extent.functions;
                        let row = &row[function as usize];
                        row.parameters.first().map_or(row.star.0, |row| row.1)
                    })
                    .filter(|&first| first != NONE && cell != NONE);
                let object = first.map_or(STAR, |first| {
                    self.unique(Kind::Super, base + cell, base + first)
                });
                self.add(dst, object);
                true
            }
            // A frame is `STAR`; `f_globals` and `f_locals` name the cells.
            PythonIdentity::INTRINSIC_GETFRAME | PythonIdentity::INSPECT_CURRENTFRAME => {
                self.open(dst);
                true
            }
            PythonIdentity::BUILTIN_EVAL | PythonIdentity::BUILTIN_EXEC => {
                self.evaluated(arguments, from);
                false
            }
            _ => false,
        }
    }

    /// The slots of an object whose value is the solver's own state.
    pub(super) fn fact(&mut self, object: u32, name: u32, dst: u32) -> bool {
        let a = self.a[object as usize];
        let kind = self.kind[object as usize];
        if name == self.dict_name {
            let space = self.unique(Kind::Space, object, NONE);
            self.add(dst, space);
        } else if name == self.class_name {
            let native = self.native_type(object);
            let types = if kind == Kind::Class {
                self.classes[a as usize].metas
            } else {
                self.classes_of(object)
            };
            self.edge(types, dst, LOAD);
            if !matches!(kind, Kind::Class | Kind::Instance) {
                let native = self.unique(Kind::Native, native, NONE);
                self.add(dst, native);
            }
        } else if name == self.words.globals && matches!(kind, Kind::Function | Kind::Bound) {
            let function = if kind == Kind::Bound {
                self.a[a as usize]
            } else {
                a
            };
            let module = self.functions[function as usize].module;
            let module = self.modules[module as usize].object;
            let space = self.unique(Kind::Space, module, NONE);
            self.add(dst, space);
        } else {
            return false;
        }
        true
    }

    /// The mapping of the globals or the locals of any frame.
    pub(super) fn any_frame(&mut self, globals: bool) -> u32 {
        if globals && !std::mem::replace(&mut self.globals_shown, true) {
            for module in 0..self.modules.len() {
                self.show_globals(module);
            }
        }
        if !globals && !std::mem::replace(&mut self.locals_shown, true) {
            for frame in 0..self.frame_module.len() as u32 {
                self.show_locals(frame);
            }
        }
        let owner = if globals {
            self.every_globals
        } else {
            self.every_locals
        };
        self.unique(Kind::Space, owner, NONE)
    }

    pub(super) fn show_globals(&mut self, module: usize) {
        let (object, every) = (self.modules[module].object, self.every_globals);
        self.project_globals(object, every);
    }

    pub(super) fn show_locals(&mut self, frame: u32) {
        let base = self.modules[self.frame_module[frame as usize] as usize].value;
        for (name, value) in self.frame(frame).locals.clone() {
            // A frame of unknown identity can address any local of this
            // name. These are distinct locations. Broadcast writes without
            // identifying the locals of unrelated frames with one another.
            let location = base + value;
            let cell = self.cell(self.every_locals, name);
            self.edge(location, cell, LOAD);
            if self.cells_held[self.every_locals as usize] {
                self.hold_value(location);
            }
            self.local_targets.entry(name).or_default().push(location);
            for key in [name, self.words.rest] {
                if let Some(&writes) = self.local_writes.get(&key) {
                    self.edge(writes, self.store_target(location), STORE);
                }
            }
        }
    }

    pub(super) fn frame(&self, from: u32) -> &extent::LexicalFrame {
        let module = &self.modules[self.frame_module[from as usize] as usize];
        &module.extent.frames[(from - module.frame) as usize]
    }

    /// `eval` and `exec` run unseen code with the globals that the call
    /// gives, or else with the names of the caller.
    fn evaluated(&mut self, arguments: Run, from: u32) {
        let rows = &self.arguments[arguments.range()];
        let listed = rows
            .iter()
            .all(|row| matches!(row.0, Pass::Positional | Pass::Keyword(_)));
        let globals = rows
            .iter()
            .find(|row| row.0 == Pass::Keyword(self.words.eval_globals))
            .or_else(|| rows.get(1).filter(|row| row.0 == Pass::Positional));
        match globals {
            Some(&(_, globals)) if listed => {
                self.watch(globals, Constraint::Evaluated { from });
            }
            _ => self.hold_caller(from),
        }
    }

    pub(super) fn hold_caller(&mut self, from: u32) {
        if from == NONE {
            for globals in [false, true] {
                let names = self.any_frame(globals);
                self.give(names);
            }
            return;
        }
        let names = self.names_of(from);
        self.give(names);
        let module = self.frame_module[from as usize];
        let module = self.modules[module as usize].object;
        let globals = self.unique(Kind::Space, module, NONE);
        self.give(globals);
    }

    /// The mapping that `locals()` gives in a frame.
    fn names_of(&mut self, from: u32) -> u32 {
        let module = &self.modules[self.frame_module[from as usize] as usize];
        let (object, base) = (module.object, module.value);
        let row = self.frame(from);
        let owner = if row.class != NONE {
            object + 1 + row.class
        } else if row.function == NONE {
            object
        } else {
            let locals = row.locals.clone();
            let known = self.kind.len() as u32;
            let names = self.unique(Kind::Names, from, NONE);
            if names == known {
                for (name, value) in locals {
                    self.location(names, name, Some(base + value));
                }
            }
            names
        };
        self.unique(Kind::Space, owner, NONE)
    }

    /// A missing row is not proof that access raises. Reading a descriptor,
    /// calling a slot and subscribing a type all have the same open case.
    pub(super) fn member_result(
        &mut self,
        owner: u32,
        name: u32,
        receiver: u32,
        action: MemberUse,
        dst: u32,
        from: u32,
    ) -> Given {
        let arguments = match action {
            MemberUse::Read => Run::default(),
            MemberUse::Invoke(arguments) => arguments,
        };
        self.each_member(owner, name, |this, read| {
            let Some(read) = read else {
                this.open_operation(OpenOperation::Unmodelled, receiver, arguments, dst);
                return;
            };
            let native = this.member_name(read, name);
            if matches!(read, NativeRead::Descriptor(_)) || matches!(action, MemberUse::Invoke(_)) {
                this.native(native, receiver, arguments, dst, from);
            } else {
                let constant = receiver != NONE
                    && matches!(
                        this.kind[receiver as usize],
                        Kind::Constant | Kind::Text | Kind::Any
                    );
                let receiver = if constant { ANY } else { receiver };
                let method = this.unique(Kind::Native, native, receiver);
                this.add(dst, method);
            }
        });
        Given::to(dst)
    }

    pub(super) fn member_name(&mut self, read: NativeRead<u32>, name: u32) -> u32 {
        let (NativeRead::Method(owner) | NativeRead::Descriptor(owner)) = read;
        *self.qualified.entry((owner, name)).or_insert_with(|| {
            let text = format!("{}.{}", self.names.text(owner), self.names.text(name));
            let id = self.names.id(&text);
            self.parts.insert(id, (read, name));
            id
        })
    }

    pub(super) fn native_type(&self, object: u32) -> u32 {
        match self.kind[object as usize] {
            Kind::Module => self.words.module,
            Kind::Function => self.words.function,
            Kind::Class => self.words.type_,
            Kind::Bound => self.words.method,
            Kind::Space | Kind::Names => self.words.dict,
            Kind::Super => self.words.super_,
            Kind::Any => self.words.constant,
            Kind::Container => self.a[object as usize],
            Kind::Text => self.words.string,
            Kind::Constant => self.scalar_types[self.a[object as usize] as usize],
            Kind::Native if self.natives.is_type(self.a[object as usize]) => self.words.type_,
            Kind::Star | Kind::Instance | Kind::Native | Kind::Finder => self.words.native,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Empty;

    impl Sources for Empty {
        fn load(&mut self, _: &str, _: Use) -> Load {
            Load::Absent
        }
    }

    #[test]
    fn only_a_declared_activation_needs_an_opaque_join() {
        // A spelling can be a type and a selector. Only the descriptor
        // can run on an attribute read. A slot can invoke either mode.
        let members = [
            NativeMember::attribute("list", "dict", NativeRead::Method("list")),
            NativeMember::attribute("dict", "field", NativeRead::Descriptor("dict")),
            NativeMember::callable("len"),
        ];
        for demand_first in [false, true] {
            let mut sources = Empty;
            let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
            let list = solver.object(Kind::Container, solver.words.list, NONE);
            let dict = solver.object(Kind::Container, solver.words.dict, NONE);
            let method = solver.words.dict;
            let field = solver.names.id("field");
            let published = solver.names.id("len");
            let missing = solver.names.id("undeclared");
            assert!(solver.natives.is_type(method));
            assert!(!solver.natives.is_type(field));
            if !demand_first {
                solver.give(list);
                solver.give(dict);
                solver.settle();
            }
            solver.demand_native(method, NativeDemand::Attribute);
            solver.demand_native(missing, NativeDemand::Slot);
            solver.demand_native(published, NativeDemand::Slot);
            assert_eq!(solver.native_dispatch.demands().count(), 0);
            solver.demand_native(field, NativeDemand::Attribute);
            solver.demand_native(method, NativeDemand::Slot);
            solver.demand_native(method, NativeDemand::Slot);
            if demand_first {
                solver.give(list);
                solver.give(dict);
                solver.settle();
            }
            assert_eq!(solver.native_dispatch.demands().count(), 2);
            for native in ["dict.field", "list.dict"] {
                let id = solver.names.find(native).expect("activated declaration");
                assert!(solver.report.unmodelled.contains(&id));
            }
        }
    }

    #[test]
    fn open_operations_report_each_label_without_admitting_a_callable() {
        let mut sources = Empty;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.observe_natives();
        // Markers can precede process exposure. No new delta is required.
        solver.give(STAR);
        solver.give(ANY);
        assert!(!solver.complete_sink());
        for kind in [
            OpenOperation::Unmodelled,
            OpenOperation::Operator,
            OpenOperation::Call,
            OpenOperation::Descriptor,
        ] {
            for _ in 0..2 {
                let dst = solver.value();
                let receiver = solver.object(Kind::Container, solver.words.result, NONE);
                solver.open_operation(kind, receiver, Run::default(), dst);
                assert!(solver.complete_sink());
                let first = solver.first_exposure().unwrap();
                assert_eq!(
                    first.cause,
                    crate::flow::solve::ExposureCause::Open(OpenOperation::Unmodelled)
                );
                assert_eq!(first.destination, None);
                assert!(solver.sets.contains(dst, STAR));
                assert!(solver.sets.contains(solver.held_values, receiver));
            }
            let label = kind.label(&solver.words);
            assert!(solver.report.unmodelled.contains(&label));
            assert!(solver.observed.as_ref().unwrap().contains(&label));
            assert!(!solver.runtime_imports.contains_key(&label));
            assert!(!solver.identities.contains_key(&label));
        }
    }

    #[test]
    fn an_unknown_member_keeps_all_effects_without_a_callable_lookup() {
        let mut sources = Empty;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.observe_natives();
        let owner = solver.words.result;
        let unknown = solver.names.id("undeclared");
        let receiver = solver.object(Kind::Container, owner, NONE);
        let dst = solver.value();
        let argument = solver.scalar(Scalar::Str("argument".into()));
        let src = solver.only(argument);
        let args = solver.pass(&[(Pass::Positional, src)]);
        solver.member_result(owner, unknown, receiver, MemberUse::Invoke(args), dst, NONE);
        let label = solver.words.unmodelled;
        assert!(solver.sets.contains(dst, STAR));
        assert!(solver.sets.contains(solver.held_values, receiver));
        assert!(solver.sets.contains(solver.held_values, argument));
        assert!(solver.sets.contains(solver.held_values, solver.registry));
        assert!(solver.report.unmodelled.contains(&label));
        assert!(solver.observed.as_ref().unwrap().contains(&label));
        assert!(!solver.runtime_imports.contains_key(&label));
        assert!(!solver.identities.contains_key(&label));
    }
}
