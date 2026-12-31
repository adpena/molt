//! Fixed-point diagnostics, explanation paths and cost accounting.

use super::*;

impl Solver<'_> {
    /// The bytes of each table: the one account that the report adds up and
    /// the memory budget reads.
    pub(super) fn tables(&self) -> Vec<(Table, usize)> {
        let modules = self.modules.iter().map(|m| {
            m.extent.return_ops.capacity() * size_of::<u32>()
                + m.extent.functions.capacity() * size_of::<Run>()
        });
        let mut tables = vec![
            (
                Table::Values,
                (self.parent.capacity() + self.watchers.capacity()) * size_of::<u32>()
                    + self.queued.capacity() * size_of::<Pending>(),
            ),
            (Table::Sets, self.sets.bytes()),
            (Table::CopyEdges, self.edges.bytes()),
            (
                Table::CycleSearch,
                self.cycle_search.bytes() + buckets::<(u32, u32)>(self.cycle_tried.capacity(), 0),
            ),
            (
                Table::Queue,
                (self.queue.capacity() + self.escapes.capacity()) * size_of::<u32>(),
            ),
            (
                Table::Objects,
                self.kind.capacity() * 19
                    + buckets::<((u8, u32, u32), u32)>(self.made.capacity(), 0)
                    + self.import_masks.capacity() * size_of::<transfer::ImportMask>()
                    + self.operand_masks.capacity() * size_of::<transfer::OperandMask>()
                    + buckets::<(u32, FieldDemand)>(self.fields.capacity(), 0),
            ),
            (
                Table::Cells,
                self.cell_rows.capacity() * size_of::<(u32, u32, u32)>()
                    + buckets::<((u32, u32), u32)>(self.cells.capacity(), 0),
            ),
            (
                Table::Globals,
                self.globals_named.bytes() + self.star_targets.bytes() + self.broadcasts.bytes(),
            ),
            (
                Table::Lookups,
                buckets::<((u32, u32), u32)>(self.lookups.capacity(), 0),
            ),
            (
                Table::BoundLookups,
                buckets::<((u32, u32), u32)>(self.bound_lookups.capacity(), 0),
            ),
            (
                Table::Derived,
                buckets::<(Derived, u32)>(self.derived.capacity(), 0),
            ),
            (
                Table::NamesRead,
                buckets::<(u32, u32)>(self.names_read.capacity(), 0),
            ),
            (
                Table::Constraints,
                self.constraints.bytes() + self.binding_rows.bytes(),
            ),
            (Table::Subscriptions, self.links.bytes()),
            (Table::CallSites, self.call_sites.bytes()),
            (Table::Dispatches, self.called.bytes()),
            (
                Table::Arguments,
                self.arguments.capacity() * size_of::<Argument>()
                    + buckets::<(Box<[Argument]>, Run)>(self.runs.capacity(), 0),
            ),
            (Table::Keywords, self.forwarding.bytes()),
            (Table::ImportCalls, self.import_calls.bytes()),
            (
                Table::Sources,
                modules.sum::<usize>()
                    + (self.scalar_types.capacity()
                        + self.scalar_names.capacity()
                        + self.reflected.capacity())
                        * size_of::<u32>()
                    + buckets::<(u32, spellings::Row)>(self.spellings.capacity(), 0),
            ),
        ];
        tables.extend(self.effects.tables());
        tables
    }

    /// The first process-wide transfer in this work order, even on an unfinished solve.
    pub fn first_exposure(&self) -> Option<ProcessExposure<'_>> {
        let first = match self.exposure {
            Exposure::Local => return None,
            Exposure::Process(first) | Exposure::Complete(first) => first,
        };
        let cause = match first.cause {
            ExposureCause::Native(name) => ExposureCause::Native(self.names.text(name.0)),
            ExposureCause::Open(kind) => ExposureCause::Open(kind),
        };
        let destination = self.source_origin(first.dst).and_then(|(module, node)| {
            let (source, _) = module.origin.as_ref()?;
            let line = source.tree().line(node);
            (line != 0).then(|| (self.names.text(module.name), line))
        });
        Some(ProcessExposure {
            cause,
            destination,
            charged: first.charged,
        })
    }

    fn source_origin(&self, value: u32) -> Option<(&Module, NodeId)> {
        for module in &self.modules {
            let count = module.extent.values;
            if (module.value..module.value + count).contains(&value) {
                let node = module.extent.origins[(value - module.value) as usize];
                return Some((module, node));
            }
        }
        None
    }

    pub(super) fn origin(&self, value: u32) -> String {
        if let Some((module, node)) = self.source_origin(value) {
            return format!("{} node {}", self.names.text(module.name), node.0);
        }
        for (&(object, name), &cell) in &self.cells {
            if cell == value {
                return match self.names.spelling(name) {
                    Some(text) => format!("cell {}.{text}", self.describe(object)),
                    None => format!("aggregate of {}", self.describe(object)),
                };
            }
        }
        format!("value {value}")
    }

    fn describe(&self, object: u32) -> String {
        let a = self.a[object as usize];
        match self.kind[object as usize] {
            Kind::Module => self.names.text(self.modules[a as usize].name).to_owned(),
            Kind::Function => {
                let (module, extent, local) = self.function(a);
                let function = &extent.functions[local];
                format!(
                    "{}.{}",
                    self.names.text(self.modules[module as usize].name),
                    self.names.text(function.name)
                )
            }
            Kind::Class => {
                let row = &self.classes[a as usize];
                let module = &self.modules[row.module as usize];
                let class = &module.extent.classes[row.local as usize];
                format!(
                    "{}.{}",
                    self.names.text(module.name),
                    self.names.text(class.name)
                )
            }
            Kind::Native => self.names.text(a).to_owned(),
            Kind::Instance | Kind::Bound | Kind::Space => {
                format!("{:?} of {}", self.kind[object as usize], self.describe(a))
            }
            kind => format!("{kind:?} {object}"),
        }
    }

    /// Where an operation lost its result, for a message.
    pub fn bottom_site(&self, site: &Bottom) -> String {
        let module = self.modules.iter().find(|module| {
            (module.origin.as_ref()).is_some_and(|&(_, source)| source == site.source)
        });
        module.map_or_else(String::new, |module| {
            let line = module.tree().line(site.node);
            format!("{:?} {}:{line}", site.kind, self.names.text(module.name))
        })
    }

    pub fn finish(&mut self) -> Report {
        let mut objects = Vec::new();
        for (key, value) in self.cell_values(self.registry) {
            let Some(entry) = self.names.spelling(key) else {
                continue;
            };
            objects.clear();
            self.sets.full(self.root(value)).members(&mut objects);
            if objects.first() == Some(&STAR) {
                (self.report.open_entries).push(entry.to_owned());
            }
            for &object in &objects {
                if self.kind[object as usize] == Kind::Module {
                    let name = self.modules[self.a[object as usize] as usize].name;
                    if name != key {
                        self.report
                            .aliases
                            .push((entry.to_owned(), self.names.text(name).to_owned()));
                    }
                }
            }
        }
        self.report.open_registry = self.cells_held[self.registry as usize];
        self.report.aliases.sort();
        self.report.open_entries.sort();
        for module in &self.modules {
            // A namespace package has no body, so it reports none.
            let Some((source, _)) = module.origin.as_ref() else {
                continue;
            };
            let tree = source.tree();
            let name = self.names.text(module.name);
            let first = |node: NodeId| match tree.node(node) {
                Node::FunctionDef { decorator_list, .. }
                | Node::ClassDef { decorator_list, .. } => {
                    tree.line(decorator_list.first().copied().unwrap_or(node))
                }
                _ => tree.line(node),
            };
            for function in &module.extent.functions {
                if self.live[(module.region + function.region) as usize] {
                    let defined = tree
                        .definition_name(function.node)
                        .unwrap_or_else(|| self.names.text(function.name));
                    // Lambdas have one name and can share a line, so the
                    // place of the body names each.
                    if let Node::Lambda { body, .. } = tree.node(function.node) {
                        let key = tree.source_key(*body);
                        (self.report.bodies)
                            .push(format!("{name}:<lambda>@{}:{}", key.col, key.line));
                        continue;
                    }
                    let row = (name, defined, first(function.node));
                    self.report
                        .bodies
                        .push(format!("{}:{}:{}", row.0, row.1, row.2));
                }
            }
            for region in 0..module.extent.regions.len() - 1 {
                if !self.live[module.region as usize + region] {
                    continue;
                }
                let run = module.extent.regions[region]..module.extent.regions[region + 1];
                for op in &module.extent.ops[run.start as usize..run.end as usize] {
                    if let Op::Test { src, .. } = *op {
                        let value = self.root(module.value + src);
                        if self.sets.is_empty(value) {
                            let node = module.extent.origins[src as usize];
                            self.report
                                .empty
                                .push(format!("{name}:{}", tree.line(node)));
                        }
                    }
                }
            }
        }
        for &class in &self.classes_made {
            let row = &self.classes[class as usize];
            let module = &self.modules[row.module as usize];
            let class = &module.extent.classes[row.local as usize];
            let tree = module.tree();
            let line = match tree.node(class.node) {
                Node::ClassDef { decorator_list, .. } => {
                    tree.line(decorator_list.first().copied().unwrap_or(class.node))
                }
                _ => tree.line(class.node),
            };
            let name = tree.definition_name(class.node).expect("class definition");
            let module = self.names.text(module.name);
            self.report.classes.push(format!("{module}:{name}:{line}"));
        }
        self.report.modules.sort();
        let open = self.report.unmodelled.iter();
        self.report.open_natives = open.map(|&id| self.names.text(id).to_owned()).collect();
        self.report.open_natives.sort();
        self.report.invalid.sort();
        self.report.excluded.sort();
        if let Some(observed) = &self.observed {
            self.report.natives = observed
                .iter()
                .map(|&id| self.names.text(id).to_owned())
                .collect();
            self.report.natives.sort_unstable();
        }
        self.report.values = self.parent.len();
        self.report.objects = self.kind.len();
        self.report.derived = self.derived.len();
        self.report.cells = self.cells.len();
        for (kind, label) in [
            (Kind::Module, "module"),
            (Kind::Function, "function"),
            (Kind::Class, "class"),
            (Kind::Instance, "instance"),
            (Kind::Container, "container"),
        ] {
            let count = (0..self.kind.len())
                .filter(|&at| self.kind[at] == kind && self.held[at])
                .count();
            self.report.held.push((label, count));
        }
        for at in 0..self.kind.len() {
            let mut label = format!("{:?}", self.kind[at]);
            let mut receiver = at;
            while self.kind[receiver] == Kind::Native && self.b[receiver] != NONE {
                receiver = self.b[receiver] as usize;
                label.push_str(&format!(" of {:?}", self.kind[receiver]));
            }
            *self.report.kinds.entry(label).or_default() += 1;
        }
        self.report.edges = EDGE_FAMILIES.into_iter().zip(self.edge_counts).collect();
        self.report.words = self.sets.words_joined;
        self.report.cost = self.cost();
        self.report.bytes = self.tables().iter().map(|row| row.1).sum();
        let mut largest: Vec<(usize, u32)> = (0..self.parent.len() as u32)
            .filter(|&value| self.parent[value as usize] == value)
            .map(|value| (self.sets.len(value), value))
            .collect();
        largest.sort_unstable_by(|left, right| right.cmp(left));
        largest.truncate(10);
        self.report.largest = largest
            .into_iter()
            .map(|(size, value)| {
                let origin = if value == self.held_values {
                    "held by unseen code".to_owned()
                } else {
                    self.origin(value)
                };
                (size, origin)
            })
            .collect();
        self.report.clone()
    }
}
