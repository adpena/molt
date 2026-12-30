//! Admit a body once and activate its operations in source order.

use super::*;

impl Solver<'_> {
    pub(super) fn scalar(&mut self, value: Scalar) -> u32 {
        self.constant_object(value, ScalarOrigin::Source)
    }

    pub(super) fn terminal_text(&mut self, text: PythonString) -> u32 {
        self.constant_object(Scalar::Str(text), ScalarOrigin::Terminal)
    }

    pub(super) fn literal(&self, index: u32) -> &Scalar {
        let (Literal(value), _) = self
            .literals
            .get_index(index as usize)
            .expect("scalar index");
        value
    }

    pub(super) fn first_constant(&self, index: u32) -> u32 {
        *self
            .literals
            .get_index(index as usize)
            .expect("scalar index")
            .1
    }

    /// A scalar has one dictionary entry. Its first object can represent
    /// the bytes privately even when public values need both origins.
    pub(super) fn intern(&mut self, value: Scalar, origin: ScalarOrigin) -> u32 {
        use indexmap::map::Entry;
        let entry = match self.literals.entry(Literal(value)) {
            Entry::Occupied(entry) => return *entry.get(),
            Entry::Vacant(entry) => entry,
        };
        let index = entry.index() as u32;
        let type_name = self.names.id(entry.key().0.type_name());
        self.texts.insert(index, type_name);
        entry.insert(self.kind.len() as u32);
        self.object(Kind::Constant, index, origin as u32)
    }

    fn constant_object(&mut self, value: Scalar, origin: ScalarOrigin) -> u32 {
        let object = self.intern(value, origin);
        if self.b[object as usize] == origin as u32 {
            return object;
        }
        self.unique(Kind::Constant, self.a[object as usize], origin as u32)
    }

    pub(super) fn enter(&mut self, region: u32) {
        if !std::mem::replace(&mut self.live[region as usize], true) {
            self.regions.push(region);
        }
    }

    /// Give a source its places in the dense columns.
    pub(super) fn install(
        &mut self,
        name: u32,
        text: &str,
        mut extent: Extent,
        origin: Option<(std::sync::Arc<ProgramSource>, SourceId)>,
        is_package: bool,
    ) -> u32 {
        let id = self.modules.len() as u32;
        let value = self.parent.len() as u32;
        self.grow_values((value + extent.values) as usize);
        let region = self.live.len() as u32;
        let regions = extent.regions.len() - 1;
        self.live.resize(self.live.len() + regions, false);
        self.region_module
            .resize(self.region_module.len() + regions, id);
        let argument = self.arguments.len() as u32;
        self.arguments.extend(
            extent
                .arguments
                .iter()
                .map(|&(pass, row)| (pass, row + value)),
        );
        let constants = std::mem::take(&mut extent.constants)
            .into_iter()
            .map(|constant| self.scalar(constant))
            .collect();
        let object = self.object(Kind::Module, id, NONE);
        let (function, class) = (self.functions.len() as u32, self.classes.len() as u32);
        let owner = canonical_import_identity(text);
        for &site in &extent.sites {
            match site {
                Site::Function(local) => {
                    let row = &extent.functions[local as usize];
                    let identity = canonical_member_identities(self.names.text(row.name))
                        .iter()
                        .find(|row_id| row.module_level && Some(row_id.0) == owner)
                        .map(|row| row.1);
                    let finder = identity.and_then(Acquisition::of).is_some();
                    self.functions.push(Function {
                        module: id,
                        local,
                        import: identity.filter(|&id| import_operand(id)),
                    });
                    let kind = if finder { Kind::Finder } else { Kind::Function };
                    self.object(kind, function + local, NONE);
                }
                Site::Class(local) => {
                    let (bases, metas) = (self.value(), self.value());
                    let prepared = self.value();
                    self.classes.push(Class {
                        module: id,
                        local,
                        bases,
                        metas,
                        prepared,
                    });
                    let object = self.object(Kind::Class, class + local, NONE);
                    let row = &extent.classes[local as usize];
                    if row.once {
                        self.cell_class.insert(value + row.cell, object);
                    }
                    for &name in &row.definite {
                        self.definite.insert((object, name));
                    }
                }
                Site::Container(kind, _)
                | Site::Tuple(kind, _)
                | Site::ImmediateList(kind, _)
                | Site::TupleHead(kind, _)
                | Site::Pairs(kind, _)
                | Site::Args(kind)
                | Site::Kwargs(kind, _) => {
                    self.object(Kind::Container, kind, NONE);
                }
            }
        }
        self.functions[function as usize..].sort_by_key(|row| row.local);
        self.classes[class as usize..].sort_by_key(|row| row.local);
        self.return_stores(value, &extent);
        for &(first, second) in &extent.cycles {
            self.merge(value + first, value + second);
        }
        let frame = self.frame_module.len() as u32;
        self.frame_module
            .resize(frame as usize + extent.frames.len(), id);
        let package = if is_package {
            text
        } else {
            text.rsplit_once('.').map_or("", |row| row.0)
        };
        let anchor = match package {
            "" => NONE,
            text => self.names.id(text),
        };
        self.modules.push(Module {
            origin,
            frame,
            name,
            package: anchor,
            object,
            value,
            region,
            argument,
            constants,
            extent: Rc::new(extent),
        });
        for (cell, text) in [
            (self.words.dunder_name, text),
            (self.words.package, package),
        ] {
            // A module may itself have been found by a computed name.
            let constant = self.terminal_text(text.into());
            let cell = self.cell(object, cell);
            self.add(cell, constant);
        }
        for symbol in sym::IMPLICIT_MODULE {
            let value = match symbol {
                // Only the source binds these.
                sym::DUNDER_ALL | sym::DUNDER_GETATTR | sym::DUNDER_DIR => continue,
                sym::DUNDER_NAME | sym::DUNDER_PACKAGE | sym::DUNDER_DEBUG => continue,
                // The type of the module has these.
                sym::DUNDER_CLASS | sym::DUNDER_DICT => continue,
                sym::DUNDER_DOC | sym::DUNDER_FILE | sym::DUNDER_CACHED => ANY,
                sym::DUNDER_BUILTINS if self.builtins != NONE => {
                    let builtins = self.builtins;
                    self.unique(Kind::Space, builtins, NONE)
                }
                _ => STAR,
            };
            let cell = self.names.id(spelling(symbol));
            let cell = self.cell(object, cell);
            self.add(cell, value);
            if symbol == sym::DUNDER_BUILTINS && self.builtins != NONE {
                let builtins = self.builtins;
                self.add(cell, builtins);
            }
        }
        let cell = self.cell(self.registry, name);
        self.add(cell, object);
        if self.globals_shown {
            self.show_globals(id as usize);
        }
        // Unseen code that holds every namespace holds this one too. The
        // order of the loads must not change the result.
        if self.cells_held[self.every_globals as usize] {
            self.hold_cells(object);
        }
        if self.locals_shown {
            for frame in frame..self.frame_module.len() as u32 {
                self.show_locals(frame);
            }
        }
        id
    }

    pub(super) fn affixes(
        &self,
        module: u32,
        fragments: Option<[u32; 2]>,
    ) -> Option<spellings::Affixes> {
        let constants = &self.modules[module as usize].constants;
        let index = |fragment: u32| self.a[constants[fragment as usize] as usize];
        fragments.map(|[prefix, suffix]| spellings::Affixes {
            prefix: index(prefix),
            suffix: index(suffix),
        })
    }

    pub(super) fn activate(&mut self, region: u32) {
        let id = self.region_module[region as usize];
        let module = &self.modules[id as usize];
        let frame = module.frame;
        let (v, o, r, p) = (
            module.value,
            module.object + 1,
            module.region,
            module.argument,
        );
        let globals = module.object;
        let local = (region - r) as usize;
        let (start, end) = (
            module.extent.regions[local],
            module.extent.regions[local + 1],
        );
        let run = |row: Run| Run {
            start: row.start + p,
            ..row
        };
        for at in start..end {
            self.site = at;
            let extent = &self.modules[id as usize].extent;
            let from = frame + extent.op_frames[at as usize];
            match extent.ops[at as usize] {
                Op::Object { dst, object } => {
                    if let Some(initial) = extent.sites[object as usize].initial() {
                        self.displays.insert(o + object, id);
                        let elements = self.cell(o + object, self.words.rest);
                        for index in initial.range() {
                            let src = self.modules[id as usize].extent.elements[index];
                            self.edge(v + src, elements, STORE);
                        }
                    }
                    self.make(o + object, from);
                    self.add(v + dst, o + object);
                }
                Op::Constant { dst, value } => {
                    let constant = self.modules[id as usize].constants[value as usize];
                    self.add(v + dst, constant);
                }
                Op::Format {
                    src,
                    fragments,
                    conversion,
                    dst,
                } => {
                    self.watch(
                        v + src,
                        Constraint::Format {
                            fragments: self.affixes(id, fragments),
                            conversion,
                            dst: v + dst,
                            usage: FormatUse::Body(from),
                        },
                    );
                }
                Op::Any { dst } => {
                    self.add(v + dst, ANY);
                }
                Op::Open { dst } => {
                    self.open(v + dst);
                }
                Op::Caught { dst } => {
                    self.open(v + dst);
                    let raised = self.raised;
                    self.edge(raised, v + dst, COPY);
                }
                Op::Copy { src, dst } => {
                    self.edge(v + src, v + dst, COPY);
                }
                Op::Global { name, dst } => {
                    self.read(globals, name, v + dst);
                    // The runtime binds the implicit slots of each module.
                    let implicit = sym::IMPLICIT_MODULE
                        .iter()
                        .any(|symbol| self.names.text(name) == spelling(*symbol));
                    if self.builtins == NONE {
                        self.open(v + dst);
                    } else if !implicit || self.names.text(name) == spelling(sym::DUNDER_DEBUG) {
                        let builtins = self.builtins;
                        self.read(builtins, name, v + dst);
                    }
                }
                Op::SetGlobal { name, src } => {
                    self.write(globals, name, v + src);
                }
                Op::ClassName { class, name, dst } => {
                    self.read(o + class, name, v + dst);
                    let row = self.a[(o + class) as usize] as usize;
                    let (prepared, key) = (self.classes[row].prepared, self.name_value(name));
                    let row = Constraint::Item {
                        key,
                        dst: v + dst,
                        from,
                    };
                    self.watch(prepared, row);
                }
                Op::SetClassName { class, name, src } => {
                    self.write(o + class, name, v + src);
                    let row = self.a[(o + class) as usize] as usize;
                    let (prepared, key) = (self.classes[row].prepared, self.name_value(name));
                    let row = Constraint::SetItem {
                        key,
                        src: v + src,
                        from,
                    };
                    self.watch(prepared, row);
                }
                Op::Attribute { object, name, dst } => {
                    self.watch(
                        v + object,
                        Constraint::Attribute {
                            name,
                            dst: v + dst,
                            from,
                        },
                    );
                }
                Op::SetAttribute { object, name, src } => {
                    self.watch(
                        v + object,
                        Constraint::SetAttribute {
                            name,
                            src: v + src,
                            from,
                        },
                    );
                }
                Op::DeleteAttribute { object, name } => {
                    self.watch(v + object, Constraint::DeleteAttribute { name, from });
                }
                Op::Item { object, key, dst } => {
                    self.watch(
                        v + object,
                        Constraint::Item {
                            key: v + key,
                            dst: v + dst,
                            from,
                        },
                    );
                }
                Op::SetItem { object, key, src } => {
                    self.watch(
                        v + object,
                        Constraint::SetItem {
                            key: v + key,
                            src: v + src,
                            from,
                        },
                    );
                }
                Op::Contents { src, dst } => {
                    self.watch(v + src, Constraint::Contents { dst: v + dst });
                }
                Op::Unpack { src, mut plan } => {
                    plan.outputs.start += v;
                    if let Some(star) = &mut plan.star {
                        star.list += o;
                    }
                    // Imprecise alternatives execute the iterator protocol
                    // once. No precise position is an input to this join.
                    for i in 0..plan.outputs.length {
                        self.edge(plan.element(), plan.target(i), LOAD);
                    }
                    self.watch(v + src, Constraint::Unpack { plan, from });
                }
                Op::Iterate { src, dst } => {
                    self.watch(v + src, Constraint::Iterate { dst: v + dst, from });
                }
                Op::Slot {
                    object,
                    name,
                    arguments,
                    dst,
                } => {
                    self.watch(
                        v + object,
                        Constraint::Slot {
                            name,
                            arguments: run(arguments),
                            dst: v + dst,
                            from,
                        },
                    );
                }
                Op::Call {
                    callee,
                    arguments,
                    dst,
                } => {
                    self.call(v + callee, run(arguments), v + dst, from);
                }
                Op::Import {
                    name,
                    level,
                    leaf,
                    dst,
                } => {
                    let row = Lazy {
                        from,
                        at,
                        name,
                        level,
                        member: NONE,
                        leaf,
                    };
                    self.import_statement(row, v + dst);
                }
                Op::ImportFrom { source, dst } => match source {
                    extent::FromSource::Registry {
                        name,
                        level,
                        member,
                    } => {
                        let row = Lazy {
                            from,
                            at,
                            name,
                            level,
                            member,
                            leaf: true,
                        };
                        self.import_statement(row, v + dst);
                    }
                    extent::FromSource::Native(symbol) => {
                        let object = self.unique(Kind::Native, symbol, NONE);
                        self.add(v + dst, object);
                    }
                    extent::FromSource::Inert => {
                        let object = self.scalar(Scalar::None);
                        self.add(v + dst, object);
                    }
                },
                Op::ImportLazy {
                    binding,
                    name,
                    level,
                    member,
                    leaf,
                } => {
                    let row = Lazy {
                        from,
                        at,
                        name,
                        level,
                        member,
                        leaf,
                    };
                    self.lazy(globals, binding, row);
                }
                Op::ImportStar { name, level } => {
                    let row = Lazy {
                        from,
                        at,
                        name,
                        level,
                        member: self.words.rest,
                        leaf: true,
                    };
                    self.import_statement(row, self.void);
                }
                Op::Test { src, then, other } => {
                    self.watch(
                        v + src,
                        Constraint::Test {
                            then: r + then,
                            other: r + other,
                            from,
                        },
                    );
                }
                Op::Binary {
                    operator,
                    left,
                    right,
                    dst,
                } => {
                    let row = Constraint::Left {
                        operator,
                        left: v + left,
                        right: v + right,
                        dst: v + dst,
                        from,
                    };
                    self.watch(v + left, row);
                    if !matches!(operator, Operator::Arithmetic { .. }) {
                        self.compared_values(operator, [v + left, v + right], v + dst);
                    }
                }
                Op::Await { src, dst } => {
                    self.watch(v + src, Constraint::Await { dst: v + dst, from });
                }
                Op::DeleteItem { object, key } => {
                    let row = Constraint::DeleteItem { key: v + key, from };
                    self.watch(v + object, row);
                }
                Op::Runtime {
                    entry,
                    arguments,
                    dst,
                } => {
                    self.native(entry, NONE, run(arguments), v + dst, from);
                }
                Op::Unmodelled { arguments, dst } => {
                    let unmodelled = self.words.unmodelled;
                    self.native(unmodelled, NONE, run(arguments), v + dst, from);
                }
                Op::Raise { src } => {
                    let raised = self.raised;
                    self.edge(v + src, raised, COPY);
                    // A raised class is called without arguments.
                    self.watch(
                        v + src,
                        Constraint::Call {
                            arguments: Run::default(),
                            dst: raised,
                            from,
                        },
                    );
                }
            }
        }
    }

    /// The definition of a site runs.
    pub(super) fn make(&mut self, object: u32, from: u32) {
        let id = self.frame_module[from as usize];
        let module = &self.modules[id as usize];
        let (v, p) = (module.value, module.argument);
        let first = module.object + 1;
        let a = self.a[object as usize];
        match self.kind[object as usize] {
            Kind::Function => {
                let (_, extent, local) = self.function(a);
                let function = &extent.functions[local];
                for &(parameter, value) in &function.defaults {
                    self.edge(v + value, v + parameter, CALL);
                }
                // A pack receives its fields through argument binding
                // instead of an Object operation.
                for (parameter, pack) in [function.star, function.mapping] {
                    if pack != NONE {
                        self.displays.insert(first + pack, id);
                        self.add(v + parameter, first + pack);
                    }
                }
                if function.generator != NONE {
                    let generator = first + function.generator;
                    let cell = self.cell(generator, self.words.rest);
                    self.edge(v + function.result, cell, STORE);
                }
            }
            Kind::Class => {
                let row = &self.classes[a as usize];
                let (bases, metas) = (row.bases, row.metas);
                self.classes_made.insert(a);
                let class = self.modules[id as usize].extent.classes[row.local as usize].clone();
                self.add(v + class.cell, object);
                let object_type = self.words.object;
                let root = self.unique(Kind::Native, object_type, NONE);
                self.add(bases, root);
                let type_ = self.words.type_;
                let type_ = self.unique(Kind::Native, type_, NONE);
                self.add(metas, type_);
                for at in class.bases.range() {
                    let (pass, value) = self.arguments[at + p as usize];
                    if pass == Pass::Star {
                        self.watch(value, Constraint::Iterate { dst: bases, from });
                    } else {
                        self.edge(value, bases, COPY);
                    }
                }
                for at in class.keywords.range() {
                    let (pass, value) = self.arguments[at + p as usize];
                    if pass == Pass::Keyword(self.words.metaclass) {
                        self.edge(value, metas, COPY);
                    }
                }
                self.watch(
                    bases,
                    Constraint::Base {
                        class: object,
                        from,
                    },
                );
                self.watch(
                    metas,
                    Constraint::Construct {
                        class: object,
                        from,
                    },
                );
                let members = self.members_of(object);
                self.watch(
                    members,
                    Constraint::Named {
                        class: object,
                        from,
                    },
                );
            }
            _ => {}
        }
    }
}
