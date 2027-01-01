//! Source admission and package-relative registry binding.

use super::*;
use molt_codegen_abi::{CompletionStep, RuntimeRoot};

/// The image observes one bit per requested spelling. Only native
/// operations also expose who asked, including requests that failed.
/// Record demand before resolution so an excluded name admitted later
/// for a different use retains its observation.
#[derive(Default)]
pub(super) struct ImportDemand {
    requested: Vec<u64>,
    native: IntSet<(u32, u32)>,
}

impl ImportDemand {
    fn record(&mut self, name: u32, native: u32) {
        let word = name as usize / 64;
        if word >= self.requested.len() {
            self.requested.resize(word + 1, 0);
        }
        self.requested[word] |= 1 << (name % 64);
        if native != NONE {
            self.native.insert((native, name));
        }
    }

    pub(super) fn asked(&self, name: u32) -> bool {
        self.requested
            .get(name as usize / 64)
            .is_some_and(|word| word & (1 << (name % 64)) != 0)
    }

    pub(super) fn natives(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.native.iter().copied()
    }
}

impl Solver<'_> {
    /// A requested program or support root cannot be deferred to guest
    /// import handling. Retain a more specific failure from the provider.
    pub(super) fn require_root(&mut self, name: u32, usage: Use) -> bool {
        let why = match self.import_for(name, Some(usage)) {
            Known::Module(module)
                if usage == Use::Native && self.modules[module as usize].origin.is_none() =>
            {
                image::RootRefusal::Namespace
            }
            Known::Module(_) => return true,
            Known::Absent => image::RootRefusal::Absent,
            Known::Invalid => image::RootRefusal::Invalid,
            Known::Excluded => image::RootRefusal::Excluded,
        };
        if self.completion == Completion::Running {
            self.completion = Completion::MissingRoot(name, why);
        }
        self.report.unfinished = true;
        false
    }

    /// Make a module live, with the packages above it.
    pub(super) fn import(&mut self, name: u32) -> Known {
        self.import_for(name, None)
    }

    /// `usage`: who asks, when it is not the code or the native that runs.
    pub(super) fn import_for(&mut self, name: u32, usage: Option<Use>) -> Known {
        // A failed member probe can be reused by an explicit import.
        // The provider answer is shared. Only the latter requires a module.
        let result = self.resolve_import(name, usage);
        if matches!(result, Known::Absent) {
            self.absence(name, usage.unwrap_or_else(|| self.import_use()));
        }
        if usage.is_none() && matches!(result, Known::Absent | Known::Excluded) {
            self.search_modules();
        }
        result
    }

    pub(super) fn search_modules(&mut self) {
        if let Some(entries) = self.import_entries {
            self.enter_runtime(entries.search);
        }
    }

    fn enter_runtime(&mut self, entry: RuntimeCallable) {
        let symbol = entry.importing_symbol().expect("an entry with roots");
        let native = self.names.id(symbol);
        self.reach(native);
    }

    fn import_use(&self) -> Use {
        if self.rooted != NONE {
            Use::Native
        } else if self.now != NONE {
            let module = &self.modules[self.region_module[self.now as usize] as usize];
            let (_, id) = module
                .origin
                .as_ref()
                .expect("only a source gives a module code");
            Use::Import(*id)
        } else if self.starting {
            Use::Root
        } else {
            Use::Unseen
        }
    }

    fn resolve_import(&mut self, name: u32, usage: Option<Use>) -> Known {
        if !self.starting {
            self.demand.record(name, self.rooted);
        }
        let usage = usage.unwrap_or_else(|| self.import_use());
        let key = (name, self.sources.access(usage));
        let answer = if let Some(&known) = self.requests.get(&key) {
            known
        } else {
            let known = self.locate(name, usage);
            self.requests.insert(key, known);
            self.by_name.entry(name).or_insert(known);
            known
        };
        if let Known::Module(module) = answer {
            self.enter(self.modules[module as usize].region);
        }
        answer
    }

    /// Only a package can supply a child. A refusal propagates to
    /// explicit descendants, even if another use admits the package.
    fn package(&self, name: u32, known: Known) -> Result<u32, Known> {
        match known {
            Known::Module(module) if self.modules[module as usize].package == name => Ok(module),
            Known::Module(_) => Err(Known::Absent),
            refusal => Err(refusal),
        }
    }

    fn locate(&mut self, name: u32, usage: Use) -> Known {
        if matches!(
            self.completion,
            Completion::SourceFailure(..) | Completion::ConflictingProvider(_)
        ) {
            return Known::Excluded;
        }
        let text = self.names.text(name).to_owned();
        let above = if let Some((parent, leaf)) = text.rsplit_once('.') {
            let parent = self.names.id(parent);
            let known = self.import_for(parent, Some(usage));
            match self.package(parent, known) {
                Ok(module) => Some((module, leaf)),
                Err(refusal) => return refusal,
            }
        } else {
            None
        };
        // Python imports the parent before it finds that the last part is empty.
        if text.is_empty() || text.ends_with('.') {
            return Known::Absent;
        }
        let start = Instant::now();
        let loaded = self.sources.load(&text, usage);
        if let Some(&Known::Module(id)) = self.by_name.get(&name) {
            let module = &self.modules[id as usize];
            let agrees = match (&loaded, &module.origin) {
                (Load::Source(loaded), Some((_, old))) => {
                    loaded.id == *old && loaded.is_package == (module.package == name)
                }
                (Load::Namespace, None) => true,
                (Load::Absent | Load::Invalid | Load::Excluded, _) => false,
                _ => false,
            };
            if agrees {
                self.report.load += start.elapsed();
                return Known::Module(id);
            }
            if matches!(loaded, Load::Source(_) | Load::Namespace) {
                self.completion = Completion::ConflictingProvider(name);
                self.report.unfinished = true;
                return Known::Excluded;
            }
        }
        let module = match loaded {
            Load::Source(loaded) => {
                for supplied in loaded.runtime_imports {
                    self.pending_source_imports.push(self.names.id(supplied));
                }
                let extent = extent::build(&loaded.source, &mut self.names);
                self.report.modules.push(text.clone());
                Ok((extent, Some((loaded.source, loaded.id)), loaded.is_package))
            }
            Load::Namespace => {
                self.report.modules.push(text.clone());
                Ok((Extent::bodiless(), None, true))
            }
            Load::Absent => Err(Known::Absent),
            Load::Invalid => Err(Known::Invalid),
            Load::Excluded => Err(Known::Excluded),
            Load::Failed(reason) => {
                self.completion = Completion::SourceFailure(name, reason);
                self.report.unfinished = true;
                self.report.load += start.elapsed();
                return Known::Excluded;
            }
        };
        self.report.load += start.elapsed();
        let (extent, origin, is_package) = match module {
            Ok(module) => module,
            Err(known) => {
                match known {
                    Known::Invalid => self.report.invalid.push(text),
                    Known::Excluded => self.report.excluded.push(text),
                    Known::Absent => (),
                    Known::Module(_) => unreachable!(),
                }
                return known;
            }
        };
        let module = self.install(name, &text, extent, origin, is_package);
        self.by_name.insert(name, Known::Module(module));
        if let Some((above, leaf)) = above {
            let leaf = self.names.id(leaf);
            let (package, child) = (
                self.modules[above as usize].object,
                self.modules[module as usize].object,
            );
            let cell = self.cell(package, leaf);
            self.add(cell, child);
        }
        if self.modules[module as usize].origin.is_none()
            && let Some(entries) = self.import_entries
        {
            self.enter_runtime(entries.namespace);
        }
        let completed = RuntimeRoot::COMPLETED
            .iter()
            .find(|root| root.name() == text);
        if let Some(root) = completed {
            self.complete(module, root.completion());
        }
        Known::Module(module)
    }

    /// The runtime takes `steps` when the body of `module` completes. No
    /// statement of the program asks for them, and no native entry does: the
    /// entry that loaded `module` declares its own roots.
    fn complete(&mut self, module: u32, steps: &[CompletionStep]) {
        let outer = (self.origin.take(), self.now, self.site, self.rooted);
        (self.now, self.site, self.rooted) = (NONE, NONE, NONE);
        let (object, from) = {
            let row = &self.modules[module as usize];
            (row.object, row.frame)
        };
        for step in steps {
            let mut targets = Vec::new();
            for root in step.modules() {
                let name = self.names.id(root.name());
                if !self.require_root(name, Use::Native) {
                    break;
                }
                let Some(target) = self.import_for(name, Some(Use::Native)).module() else {
                    break;
                };
                targets.push(self.modules[target as usize].object);
            }
            if targets.len() != step.modules().len() {
                break;
            }
            match step {
                CompletionStep::Load(_) => {}
                CompletionStep::Call { function, .. } => {
                    let name = self.names.id(function.as_str());
                    let callee = self.value();
                    self.read(object, name, callee);
                    let arguments: Vec<_> = targets
                        .into_iter()
                        .map(|target| (Pass::Positional, self.only(target)))
                        .collect();
                    let arguments = self.pass(&arguments);
                    let dst = self.void;
                    self.call(callee, arguments, dst, from);
                }
                CompletionStep::Store { name, .. } => {
                    let name = self.names.id(name.as_str());
                    let src = self.only(object);
                    for target in targets {
                        self.write(target, name, src);
                    }
                }
            }
        }
        (self.origin, self.now, self.site, self.rooted) = outer;
    }

    /// A denied request never acquires a registry edge. Otherwise a later
    /// successful import by another source would silently satisfy this one.
    pub(super) fn registered(&mut self, full: u32) -> Option<u32> {
        match self.import(full) {
            Known::Invalid | Known::Excluded => {
                self.open(self.raised);
                None
            }
            Known::Module(_) => Some(self.cell(self.registry, full)),
            Known::Absent => {
                let cell = self.cell(self.registry, full);
                self.open(cell);
                Some(cell)
            }
        }
    }

    /// Can the requested path supply a child to the code that runs? A native
    /// operation exposes even an absent request.
    pub(super) fn has_children(&self, full: u32) -> bool {
        let access = self.sources.access(self.import_use());
        self.rooted != NONE
            || self
                .requests
                .get(&(full, access))
                .is_none_or(|&known| self.package(full, known) != Err(Known::Absent))
    }

    /// The import of a package member binds the submodule of that name.
    pub(super) fn import_child(&mut self, full: u32, member: u32, dst: u32) {
        // An attribute can bind without a child. Check the active
        // access here, since an __all__ reader may run long after the
        // registry lookup. Dotted names still demand their intermediates.
        if !self.names.text(member).contains('.') && !self.has_children(full) {
            return;
        }
        let usage = self.import_use();
        let child = format!("{}.{}", self.names.text(full), self.names.text(member));
        let child = self.names.id(&child);
        if self.resolve_import(child, Some(usage)).module().is_some() {
            let cell = self.cell(self.registry, child);
            self.edge(cell, dst, LOAD);
        } else if let Some(&Known::Module(package)) = self.by_name.get(&full)
            && self.modules[package as usize].package == full
        {
            let object = self.modules[package as usize].object;
            let attribute = self.cell(object, member);
            self.probed.insert(attribute);
        }
        // The probe forgives the absence of the child, not of its parent.
        self.absence_above(child, usage);
    }

    /// Bind an import statement's result.
    pub(super) fn import_member(
        &mut self,
        full: u32,
        member: u32,
        leaf: bool,
        dst: u32,
        from: u32,
    ) -> Given {
        let Some(cell) = self.registered(full) else {
            return Given::to(dst);
        };
        if member == NONE {
            let cell = if leaf {
                cell
            } else {
                let text = self.names.text(full);
                let top = text.split('.').next().unwrap_or(text).to_owned();
                let top = self.names.id(&top);
                // Admission of the entire chain already checked this parent.
                self.cell(self.registry, top)
            };
            self.edge(cell, dst, LOAD)
        } else if member == self.words.rest {
            self.watch(
                cell,
                Constraint::Exports {
                    full,
                    from,
                    usage: ExportUse::Bind,
                },
            )
        } else {
            let row = Constraint::Attribute {
                name: member,
                dst,
                from,
            };
            self.import_child(full, member, dst);
            self.watch(cell, row)
        }
    }

    /// Once the anchor is resolved, both import call forms have the
    /// same member demands. An empty fromlist can return the head relative
    /// to the anchor. A nonempty one returns the requested module.
    pub(super) fn imported_call(
        &mut self,
        full: u32,
        tail: u32,
        fromlist: u32,
        leaf: bool,
        dst: u32,
        from: u32,
    ) -> Given {
        // A plain dotted __import__ loads the whole path but binds only
        // the head. With a dynamic fromlist either result is possible.
        let dotted = !leaf && self.names.text(tail).contains('.');
        let output = if dotted && fromlist == NONE {
            self.void
        } else {
            dst
        };
        let given = self.import_member(full, NONE, true, output, from);
        if !leaf && let Some((_, suffix)) = self.names.text(tail).split_once('.') {
            let name = self.names.text(full);
            let head = name[..name.len() - suffix.len() - 1].to_owned();
            let head = self.names.id(&head);
            if output == self.void {
                return self.import_member(head, NONE, true, dst, from);
            }
            self.import_member(head, NONE, true, dst, from);
        }
        if fromlist != NONE {
            let element = self.derive(Derived::Element(fromlist)).0;
            self.watch(fromlist, Constraint::Iterate { dst: element, from });
            self.watch(element, Constraint::FromList { full, dst, from });
        }
        given
    }

    pub(super) fn import_statement(&mut self, row: Lazy, dst: u32) -> Given {
        let Lazy {
            from,
            at,
            name,
            level,
            member,
            leaf,
        } = row;
        if level == 0 {
            return self.import_member(name, member, leaf, dst, from);
        }
        if from == NONE {
            return self.unknown_import(dst, from, at);
        }
        let module = &self.modules[self.frame_module[from as usize] as usize];
        let (object, package) = (module.object, module.package);
        if package != NONE {
            // The loader sets the anchor before the code runs, so this name
            // is known, also when unseen code can store another anchor.
            if let Some(full) = package_relative_name(
                self.names.text(package),
                level as usize,
                self.names.text(name),
            ) {
                let full = self.names.id(&full);
                self.import_member(full, member, leaf, dst, from);
            } else {
                self.open(self.raised);
            }
        }
        let package = self.cell(object, self.words.package);
        let row = Constraint::Relative {
            level,
            name,
            binding: RelativeBinding::Statement { member, leaf },
            dst,
            from,
            at,
        };
        self.watch(package, row)
    }
}
