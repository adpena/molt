//! Bind catalog import operations at the call site. An expansion can supply
//! several different roles. A tuple's positions are immutable even when its
//! elements grow or the argument acquires another alternative.
use super::*;
use crate::catalog_generated::ImportCallable;

#[derive(Clone, Copy)]
pub(super) struct Call {
    pub signature: ImportCallable,
    pub dst: u32,
    pub from: u32,
    arguments: Run,
    /// A Python implementation continues through its body. Native calls
    /// still owe the opaque effect if the arguments cannot be resolved.
    native: Option<u32>,
    opaque: bool,
}

/// A point just before an expansion. Different paths of the same width
/// feed the same ordered prefix and share the rest of the computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ImportCursor {
    call: u32,
    pub next: u32,
    pub width: u32,
}

/// A forwarded argument pack supplies separate positive evidence for an
/// empty alternative and for the first value of a nonempty alternative.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Pack {
    Empty,
    Nonempty(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Rejected,
    /// One or more reachable argument paths still depend on their values.
    Check(u32),
    Possible,
}

#[derive(Default)]
pub(super) struct Calls {
    delayed: Vec<Call>,
    pub prefixes: IntMap<ImportCursor, u32>,
    bindings: IntMap<(u32, Run), Binding>,
    /// (name value, level value, earlier paths) per import transaction.
    checks: Vec<(u32, u32, Binding)>,
}

impl Calls {
    pub(super) fn bytes(&self) -> usize {
        self.checks.capacity() * size_of::<(u32, u32, Binding)>()
            + self.delayed.capacity() * size_of::<Call>()
            + self.prefixes.capacity() * (size_of::<(ImportCursor, u32)>() + 1)
            + self.bindings.capacity() * (size_of::<((u32, Run), Binding)>() + 1)
    }

    pub(super) fn call(&self, cursor: ImportCursor) -> Call {
        self.delayed[cursor.call as usize]
    }

    fn record(&mut self, call: Call, operands: Option<(u32, u32)>) {
        let Some(native) = call.native else { return };
        let state = self
            .bindings
            .entry((native, call.arguments))
            .or_insert(Binding::Rejected);
        if *state == Binding::Possible {
            return;
        }
        if let Some((name, level)) = operands {
            if call.signature.behavior == crate::catalog_generated::ImportBehavior::Dunder {
                let index = u32::try_from(self.checks.len()).expect("import operand path");
                self.checks.push((name, level, *state));
                *state = Binding::Check(index);
            } else {
                *state = Binding::Possible;
            }
        }
    }
}

impl Solver<'_> {
    pub(super) fn import_level(&self, object: u32) -> Option<u32> {
        if self.kind[object as usize] == Kind::Constant
            && let Scalar::Int(PyInt::Small(level)) = self.literal(self.a[object as usize])
        {
            u32::try_from(*level).ok()
        } else {
            None
        }
    }

    /// Decide only at quiescence. Another expansion can supply a different
    /// name, or make an empty tail relative to a nonempty package.
    pub(super) fn rejects_import(&self, native: u32, arguments: Run) -> bool {
        let Some(mut state) = self
            .import_calls
            .bindings
            .get(&(native, arguments))
            .copied()
        else {
            return false;
        };
        while let Binding::Check(index) = state {
            let (name, level, earlier) = self.import_calls.checks[index as usize];
            if self.nothing(name)
                || !self
                    .sets
                    .full(self.root(name))
                    .objects()
                    .all(|object| self.all_text(object, |text| text.as_utf8() == Some("")))
            {
                return false;
            }
            if level != NONE
                && (self.nothing(level)
                    || !self
                        .sets
                        .full(self.root(level))
                        .objects()
                        .all(|object| self.import_level(object) == Some(0)))
            {
                return false;
            }
            state = earlier;
        }
        state == Binding::Rejected
    }

    /// Project package facts separately for each Globals operand. On the
    /// fallback through __name__, a package's __path__ makes its own name
    /// an anchor. A path in another dictionary must not supply that proof.
    pub(super) fn package_context(&mut self, object: u32, package: u32) {
        let module = self.derive(Derived::ModuleName(object)).0;
        let path = self.derive(Derived::PackagePath(object)).0;
        let path_key = self.names.id(molt_codegen_abi::NameId::DunderPath.as_str());
        let mapping = self.only(object);
        let site = self.display(object);
        for (key, dst) in [
            (self.words.package, package),
            (self.words.dunder_name, module),
            (path_key, path),
        ] {
            match site {
                Some((_, Site::Pairs(..))) if key == path_key => {
                    // Unknown entries already keep Target open. Only a
                    // named field witnesses the existence of this key.
                    self.observe_name(object, key, dst);
                }
                Some((_, Site::Pairs(..) | Site::Kwargs(..))) => {
                    self.watch(
                        mapping,
                        Constraint::Keyword {
                            keys: Keywords::One(key),
                            dst,
                        },
                    );
                }
                _ => {
                    let key = self.name_value(key);
                    self.watch(
                        mapping,
                        Constraint::Item {
                            key,
                            dst,
                            from: NONE,
                        },
                    );
                }
            }
        }
        self.watch(module, Constraint::PackageParent { dst: package });
        self.watch(path, Constraint::PackagePath { module, package });
    }

    pub(super) fn import_call(
        &mut self,
        signature: ImportCallable,
        receiver: u32,
        arguments: Run,
        dst: u32,
        from: u32,
        native: Option<u32>,
    ) {
        let mut call = Call {
            signature,
            dst,
            from,
            arguments,
            native,
            opaque: false,
        };
        let mut prefix = Vec::with_capacity(signature.parameter_names.len());
        if receiver != NONE {
            prefix.push(receiver);
        }
        let mut mapping = false;
        let mut spread = None;
        for at in arguments.range() {
            match self.arguments[at].0 {
                Pass::Mapping => mapping = true,
                Pass::Star | Pass::Each => {
                    spread.get_or_insert(at);
                }
                Pass::Positional
                    if spread.is_none() && prefix.len() <= signature.parameter_names.len() =>
                {
                    prefix.push(self.arguments[at].1)
                }
                _ => {}
            }
        }
        if mapping || spread.is_some() {
            self.expand_arguments(arguments);
        }
        if mapping {
            self.opaque_import(&mut call);
        }
        if let Some(at) = spread {
            let id = u32::try_from(self.import_calls.delayed.len()).expect("import call id");
            self.import_calls.delayed.push(call);
            self.continue_import(id, at as u32 - arguments.start, prefix);
        } else {
            self.bind_import(call, prefix);
        }
    }

    fn opaque_import(&mut self, call: &mut Call) {
        if std::mem::replace(&mut call.opaque, true) {
            return;
        }
        self.unknown_import(call.dst, call.from, NONE);
        if let Some(native) = call.native {
            self.apply_native_effect(native, NONE, call.arguments, call.dst, call.from);
        }
    }

    fn reject_import(&mut self, call: Call) {
        self.import_calls.record(call, None);
        self.open(self.raised);
    }

    /// Cross the explicit positions up to the next spread. The prefix
    /// values belong to the cursor, never to a particular tuple witness.
    /// Only the first path installs the watcher. Later paths add edges.
    fn continue_import(&mut self, id: u32, mut next: u32, mut prefix: Vec<u32>) {
        let call = self.import_calls.delayed[id as usize];
        let args = call.arguments;
        let limit = call.signature.argument_roles.len();
        if prefix.len() > limit {
            return self.reject_import(call);
        }
        while next < args.length {
            match self.arguments[(args.start + next) as usize] {
                (Pass::Positional, value) => {
                    if prefix.len() == limit {
                        return self.reject_import(call);
                    }
                    prefix.push(value);
                }
                (Pass::Star | Pass::Each, _) => break,
                _ => {}
            }
            next += 1;
        }
        let width = prefix.len() as u32;
        let cursor = ImportCursor {
            call: id,
            next,
            width,
        };
        let start = self.parent.len() as u32;
        let (base, fresh) = match self.import_calls.prefixes.entry(cursor) {
            std::collections::hash_map::Entry::Occupied(row) => (*row.get(), false),
            std::collections::hash_map::Entry::Vacant(row) => (*row.insert(start), true),
        };
        if fresh {
            self.grow_values(self.parent.len() + prefix.len());
        }
        for (i, src) in prefix.into_iter().enumerate() {
            self.edge(src, base + i as u32, CALL);
        }
        if !fresh {
            return;
        }
        if next == args.length {
            self.bind_import(call, (base..base + width).collect());
        } else {
            let (pass, value) = self.arguments[(args.start + next) as usize];
            let source = if pass == Pass::Each {
                self.only(STAR)
            } else {
                value
            };
            self.watch(source, Constraint::ImportSpread(cursor));
        }
    }

    pub(super) fn spread_import(&mut self, cursor: ImportCursor, object: u32) {
        let mut call = self.import_calls.call(cursor);
        let base = self.import_calls.prefixes[&cursor];
        let prefix = base..base + cursor.width;
        let available = call.signature.argument_roles.len() - cursor.width as usize;
        let site = self.display(object);
        if let Some((module, Site::Tuple(_, run))) = site {
            if run.length as usize > available {
                return self.reject_import(call);
            }
            let row = &self.modules[module];
            let items = run.range().map(|i| row.value + row.extent.elements[i]);
            self.continue_import(cursor.call, cursor.next + 1, prefix.chain(items).collect());
            return;
        }
        self.opaque_import(&mut call);
        self.import_calls.delayed[cursor.call as usize] = call;
        if let Some((_, Site::Args(_))) = site {
            let empty = self.derive(Derived::EmptyPack(object)).0;
            let first = self.derive(Derived::PackHead(object)).0;
            self.watch(empty, Constraint::ImportPack(cursor, Pack::Empty));
            self.watch(
                first,
                Constraint::ImportPack(cursor, Pack::Nonempty(object)),
            );
        } else {
            if !matches!(site, Some((_, Site::TupleHead(..)))) {
                self.resume_import(cursor, Pack::Empty);
            }
            self.resume_import(cursor, Pack::Nonempty(object));
        }
    }

    pub(super) fn resume_import(&mut self, cursor: ImportCursor, pack: Pack) {
        let base = self.import_calls.prefixes[&cursor];
        let mut slots: Vec<_> = (base..base + cursor.width).collect();
        let Pack::Nonempty(object) = pack else {
            return self.continue_import(cursor.call, cursor.next + 1, slots);
        };
        let call = self.import_calls.call(cursor);
        let limit = call.signature.argument_roles.len();
        if slots.len() == limit {
            return self.reject_import(call);
        }
        let (pass, value) = self.arguments[(call.arguments.start + cursor.next) as usize];
        let all = if pass == Pass::Each {
            value
        } else {
            let operand = self.only(object);
            self.expanded_argument(Pass::Star, operand)
        };
        let first = match self.display(object) {
            Some((_, Site::Args(_))) => self.derive(Derived::PackHead(object)).0,
            Some((module, Site::TupleHead(_, run))) => {
                let row = &self.modules[module];
                row.value + row.extent.elements[run.start as usize]
            }
            _ => all,
        };
        // Every feasible width can place an explicit suffix in a different
        // slot. Once the known head is consumed only the union is available.
        slots.push(first);
        while slots.len() < limit {
            self.continue_import(cursor.call, cursor.next + 1, slots.clone());
            slots.push(all);
        }
        self.continue_import(cursor.call, cursor.next + 1, slots);
    }

    fn bind_import(&mut self, call: Call, mut slots: Vec<u32>) {
        let signature = call.signature;
        let names = signature.parameter_names;
        if slots.len() > names.len() {
            return self.reject_import(call);
        }
        slots.resize(names.len(), NONE);
        let mut mapping = false;
        for at in call.arguments.range() {
            let (pass, value) = self.arguments[at];
            if let Pass::Keyword(name) = pass {
                let Some(index) = names.iter().position(|&s| s == self.names.text(name)) else {
                    return self.reject_import(call);
                };
                if signature.positional_only || slots[index] != NONE {
                    return self.reject_import(call);
                }
                slots[index] = value;
            }
            mapping |= matches!(pass, Pass::Mapping | Pass::Each);
        }
        let mut optional_level = false;
        if mapping && !signature.positional_only {
            for (index, slot) in slots.iter_mut().enumerate() {
                if *slot != NONE {
                    continue;
                }
                let key = self.names.id(names[index]);
                optional_level |= signature.argument_roles[index] == ImportArgumentRole::Level;
                *slot = self.memo(Derived::ImportKeyword(call.arguments, key), |this, dst| {
                    for at in call.arguments.range() {
                        match this.arguments[at] {
                            (Pass::Mapping, value) => {
                                this.watch(
                                    value,
                                    Constraint::Keyword {
                                        keys: Keywords::One(key),
                                        dst,
                                    },
                                );
                            }
                            (Pass::Each, value) => {
                                this.edge(value, dst, CALL);
                            }
                            _ => {}
                        }
                    }
                });
            }
        }
        if slots[..signature.minimum_arguments].contains(&NONE) {
            return self.reject_import(call);
        }
        let role = |wanted| {
            signature
                .argument_roles
                .iter()
                .position(|&role| role == wanted)
                .map_or(NONE, |i| slots[i])
        };
        let name = role(ImportArgumentRole::Name);
        let fallback = role(ImportArgumentRole::Fallback);
        let Call { dst, from, .. } = call;
        if fallback != NONE {
            self.edge(fallback, dst, CALL);
        }
        if signature.behavior == ImportBehavior::Finder {
            self.open(dst);
        }
        let fromlist = role(ImportArgumentRole::Fromlist);
        let level = role(ImportArgumentRole::Level);
        self.import_calls.record(call, Some((name, level)));
        if level != NONE {
            let globals = role(ImportArgumentRole::Globals);
            self.watch(
                level,
                Constraint::Level {
                    globals,
                    name,
                    fromlist,
                    dst,
                    from,
                },
            );
            if !optional_level {
                return;
            }
        }
        self.watch(
            name,
            Constraint::ImportName {
                package: role(ImportArgumentRole::Package),
                fromlist,
                level: 0,
                leaf: signature.behavior != ImportBehavior::Dunder,
                dst,
                from,
            },
        );
    }
}
