//! Effect activity, class preparation facts and callback taint: which effect
//! points run user code and where a callback may have run.

use super::*;

impl<'a> Evaluator<'a> {
    /// Solve which effect points run user code, with the taint they spread.
    pub(super) fn solve_activity(&mut self) {
        let entry_tainted = self.entry_tainted;
        self.entry_tainted = false;
        self.solve_activity_from_entry();
        self.tainted_local = self.tainted.clone();
        self.entry_tainted = entry_tainted;
        if entry_tainted {
            self.solve_activity_from_entry();
        }
    }

    pub(super) fn solve_activity_from_entry(&mut self) {
        loop {
            let cfg = self.table.graphs[self.scope.index()].cfg();
            let blocks = cfg.blocks.len();
            let mut tainted = vec![false; blocks];
            let mut reached = vec![false; blocks];
            reached[cfg.entry.index()] = true;
            tainted[cfg.entry.index()] = self.entry_tainted;
            let mut work = vec![cfg.entry];
            while let Some(block) = work.pop() {
                let start = tainted[block.index()];
                let end = start
                    || (0..cfg.blocks[block.index()].events.len()).any(|index| {
                        self.active
                            .get(&EventRef {
                                block,
                                index: index as u32,
                            })
                            .copied()
                            .unwrap_or(false)
                    });
                let mut targets = cfg.successors(block);
                if let Some(handler) = cfg.blocks[block.index()].exception {
                    targets.push(handler);
                }
                for target in targets {
                    let index = target.index();
                    if !reached[index] || (end && !tainted[index]) {
                        reached[index] = true;
                        tainted[index] |= end;
                        work.push(target);
                    }
                }
            }
            self.tainted = tainted;
            let mut changed = false;
            for (block_index, block) in cfg.blocks.iter().enumerate() {
                for (index, event) in block.events.iter().enumerate() {
                    let Event::Effect { node, kind } = event else {
                        continue;
                    };
                    let at = EventRef {
                        block: BlockId(block_index as u32),
                        index: index as u32,
                    };
                    let active = self.effect_runs_code(*node, *kind, at);
                    let previous = self.active.insert(at, active).unwrap_or(false);
                    changed |= active && !previous;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Start with every truth conversion able to run Python. Prove sites
    /// inert only from the current conservative, pre-conversion operand.
    /// A restart gives the improved binding to later sites.
    pub(super) fn refine_truth_activity(&mut self, results: &mut Results) -> bool {
        let cfg = self.table.graphs[self.scope.index()].cfg();
        let previous = self.inert_truth_conversions.len();
        for (block, operations) in cfg.blocks.iter().enumerate() {
            for (index, operation) in operations.events.iter().enumerate() {
                let Event::Effect {
                    node,
                    kind: EffectKind::TruthConversion,
                } = *operation
                else {
                    continue;
                };
                let at = EventRef {
                    block: BlockId(block as u32),
                    index: index as u32,
                };
                if !self.inert_truth_conversions.contains(&at)
                    && !self.truth_conversion_runs_code(results, node)
                {
                    self.inert_truth_conversions.insert(at);
                }
            }
        }
        previous != self.inert_truth_conversions.len()
    }

    /// Whether the effect point may run user code (`EXECUTES_ARBITRARY_PYTHON`).
    pub(super) fn effect_runs_code(&self, node: NodeId, kind: EffectKind, at: EventRef) -> bool {
        if kind == EffectKind::TruthConversion {
            return !self.inert_truth_conversions.contains(&at);
        }
        if kind == EffectKind::Operation && scalar_constant_operation(self.tree, node) {
            return false;
        }
        if kind != EffectKind::Import {
            return !self.inert_wrappers.contains(&node);
        }
        let canonical_before = self.canonical_imports_available(at);
        match self.tree.node(node) {
            Node::Alias { .. } => {
                // One alias of `import a, b`: the statement is canonical only
                // when every alias is.
                let Some(statement) = self.tree.parent(node) else {
                    return true;
                };
                let Node::Import { names, .. } = self.tree.node(statement) else {
                    // The star alias of `from m import *`.
                    return true;
                };
                !(canonical_before
                    && names.iter().all(|&alias| {
                        let Node::Alias { name, asname } = self.tree.node(alias) else {
                            return false;
                        };
                        let module = if asname.is_some() {
                            &**name
                        } else {
                            name.split('.').next().unwrap_or(name)
                        };
                        canonical_import_identity(module).is_some()
                            && self.provider_is_canonical(name)
                    }))
            }
            Node::ImportFrom {
                module,
                names,
                level,
                ..
            } => {
                let star = names.iter().any(|&alias| {
                    matches!(self.tree.node(alias), Node::Alias { name, .. } if &**name == "*")
                });
                if *level == 0
                    && let Some(module) = module
                    && is_compiler_intrinsics_module(module)
                    && !star
                {
                    return false;
                }
                let Some(module) = module.as_deref().filter(|_| *level == 0) else {
                    return true;
                };
                !(canonical_before
                    && self.provider_is_canonical(module)
                    && names.iter().all(|&alias| {
                        let Node::Alias { name, .. } = self.tree.node(alias) else {
                            return false;
                        };
                        let qualified = format!("{module}.{name}");
                        &**name != "*"
                            && self.provider_is_canonical(&qualified)
                            && (canonical_import_identity(module).is_some()
                                || canonical_import_identity(&qualified).is_some())
                    }))
            }
            _ => true,
        }
    }

    pub(super) fn provider_is_canonical(&self, module: &str) -> bool {
        !self.policy.noncanonical_imports.iter().any(|excluded| {
            module == excluded
                || module
                    .strip_prefix(excluded.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    pub(super) fn canonical_imports_available(&self, at: EventRef) -> bool {
        self.policy.canonical_imports
            && !self
                .invalid_members_at(at, PythonMember::IMPORT_HOOKS.mask())
                .maybe
                .intersects(PythonMember::IMPORT_HOOKS.mask())
    }

    /// The members invalid just before event `at`.
    /// `plain_preparation` for a class statement of this scope: a native
    /// root under Molt's preparation, or the exact builder with no keywords
    /// and bases that are `object` or plain local classes.
    pub(super) fn class_preparation_plain(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> bool {
        let Node::ClassDef {
            bases, keywords, ..
        } = self.tree.node(definition)
        else {
            return false;
        };
        let (bases, keywords) = (bases.clone(), keywords.clone());
        let object = PythonIdentity::BUILTIN_OBJECT.mask();
        let mut base_identities = Vec::with_capacity(bases.len());
        let mut native_bases = Vec::with_capacity(bases.len());
        for base in &bases {
            let (identities, native) = if matches!(self.tree.node(*base), Node::Starred { .. }) {
                (None, false)
            } else {
                let fact = self.expression(results, *base);
                let proofs = results.get(fact.result).class_call_proofs;
                (
                    Some(fact.identities),
                    proofs & crate::facts::result::NATIVE_CLASS != 0,
                )
            };
            base_identities.push(identities);
            native_bases.push(native);
        }
        let native_root =
            bases.is_empty() || (bases.len() == 1 && base_identities[0] == Some(object));
        if self.policy.native_class_preparation
            && self.scope_is_stable()
            && native_root
            && keywords.is_empty()
        {
            return true;
        }
        if !keywords.is_empty() || !self.builder_exact(definition) {
            return false;
        }
        bases
            .iter()
            .zip(&base_identities)
            .zip(&native_bases)
            .all(|((base, identities), native)| {
                *identities == Some(object) || *native || self.plain_class_value(results, *base)
            })
    }

    /// Whether `__build_class__` at a class statement is the exact builtin.
    pub(super) fn builder_exact(&self, definition: NodeId) -> bool {
        if self.builtins_rebindable {
            return false;
        }
        let cfg = self.table.graphs[self.scope.index()].cfg();
        for (block_index, block) in cfg.blocks.iter().enumerate() {
            for (index, candidate) in block.events.iter().enumerate() {
                if matches!(candidate, Event::Define { node } if *node == definition) {
                    let at = EventRef {
                        block: BlockId(block_index as u32),
                        index: index as u32,
                    };
                    return !self
                        .invalid_members_at(at, PythonMember::BUILTINS_BUILD_CLASS.mask())
                        .maybe
                        .intersects(PythonMember::BUILTINS_BUILD_CLASS.mask());
                }
            }
        }
        false
    }

    /// `_plain_class_value`: a base that reads exactly one local class
    /// statement whose metaclass is `type`.
    pub(super) fn plain_class_value(&mut self, results: &mut Results, base: NodeId) -> bool {
        if !matches!(self.tree.node(base), Node::Name { .. }) {
            return false;
        }
        let Some((at, var, value)) = self.reads.get(&base).copied() else {
            return false;
        };
        let (fact, result) = self.name_read(results, at, var, value);
        if fact.invalidated {
            return false;
        }
        let allowed = PythonIdentity::USER_CLASS.mask() | OTHER_IDENTITY | UNBOUND_IDENTITY;
        let identities = results.get(result).identities | fact.identities;
        if !(fact.identities & !allowed).is_empty()
            || !fact
                .identities
                .intersects(PythonIdentity::USER_CLASS.mask())
        {
            return false;
        }
        let _ = identities;
        // A cut child (HF-1042) unions the origins of nested contents; its
        // origins are a may-set and never name the value itself.
        if results.get(result).cut {
            return false;
        }
        let origins = results.keys(results.get(result).source_origins).to_vec();
        let [origin] = origins.as_slice() else {
            return false;
        };
        let Some(class) = self.tree.walk(Tree::ROOT).into_iter().find(|&node| {
            matches!(self.tree.node(node), Node::ClassDef { .. })
                && self.tree.source_key(node) == *origin
        }) else {
            return false;
        };
        // The defining scope decides the class's preparation
        // (`PythonSourceClass.plain_metaclass`).
        if self.define_event(class).is_some() {
            self.class_plain_metaclass(results, class)
        } else {
            self.plain_classes.get(&class).copied().unwrap_or(false)
        }
    }

    /// The plain-metaclass fact of every class this scope or a scope
    /// enclosing it defines, as an activation defined here inherits it.
    pub(super) fn inherited_plain_classes(
        &mut self,
        results: &mut Results,
    ) -> HashMap<NodeId, bool> {
        if let Some(classes) = &self.inherited_classes {
            return classes.clone();
        }
        let mut classes = self.plain_classes.clone();
        let defined: Vec<NodeId> = self.table.graphs[self.scope.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| block.events.iter())
            .filter_map(|event| match event {
                Event::Define { node }
                    if matches!(self.tree.node(*node), Node::ClassDef { .. }) =>
                {
                    Some(*node)
                }
                _ => None,
            })
            .collect();
        for class in defined {
            let plain = self.class_plain_metaclass(results, class);
            classes.insert(class, plain);
        }
        if self.classes_final {
            self.inherited_classes = Some(classes.clone());
        }
        classes
    }

    /// `PythonSourceClass.plain_metaclass`: plain preparation, the exact
    /// builder and no decorators.
    pub(super) fn class_plain_metaclass(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> bool {
        let Node::ClassDef { decorator_list, .. } = self.tree.node(definition) else {
            return false;
        };
        decorator_list.is_empty()
            && self.builder_exact(definition)
            && self.class_preparation_plain(results, definition)
    }

    /// Whether this scope's activation namespace is the module's own
    /// (`activation_namespace_stable`): the module and the class bodies it
    /// runs eagerly.
    pub(super) fn scope_is_stable(&self) -> bool {
        let mut current = Some(self.scope);
        while let Some(scope) = current {
            let info = self.table.scopes.scope(scope);
            match info.kind {
                crate::closed_world::scope::ScopeKind::Module => return true,
                crate::closed_world::scope::ScopeKind::Class => current = info.parent,
                _ => return false,
            }
        }
        true
    }

    /// Whether a class-namespace access at `at` may meet a custom mapping,
    /// or a key a callback added since the body began. A callback holds the
    /// body's own dictionary only through a frame whose locals it writes, or
    /// when the body itself reflects its namespace. The graph inventories
    /// frame-locals writers from 3.13 on (PEP 667); a class frame exposed
    /// its dictionary before that too.
    pub(super) fn class_namespace_open(&self, at: EventRef) -> bool {
        self.dynamic_namespace
            || (self.tainted_locally_before(at)
                && (self.reflects_class_namespace
                    || self.policy.target_minor < 13
                    || self.callback.writes_frame_locals()))
    }

    /// Whether the body names a builtin that yields or runs code in the
    /// calling frame's namespace. An alias of one is a reflection the
    /// namespace graph reports (`escaped_namespace_builtin`).
    pub(super) fn body_reflects_namespace(&self) -> bool {
        const READERS: IdentityMask = LOCALS_READER_CALL_IDENTITIES
            .union(PythonIdentity::BUILTIN_EVAL.mask())
            .union(PythonIdentity::BUILTIN_EXEC.mask());
        self.table.graphs[self.scope.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| {
                let Event::Effect { node, .. } = event else {
                    return false;
                };
                let Node::Call { func, .. } = self.tree.node(*node) else {
                    return false;
                };
                let (Node::Name { id: name, .. } | Node::Attribute { attr: name, .. }) =
                    self.tree.node(*func)
                else {
                    return false;
                };
                molt_python_identity::builtin_identity(name)
                    .is_some_and(|(identity, _)| identity.mask().intersects(READERS))
            })
    }

    /// Whether a callback may have run in this body before event `at`.
    pub(super) fn tainted_locally_before(&self, at: EventRef) -> bool {
        self.tainted_local[at.block.index()]
            || (0..at.index).any(|index| {
                self.active
                    .get(&EventRef {
                        block: at.block,
                        index,
                    })
                    .copied()
                    .unwrap_or(false)
            })
    }

    /// Whether a callback may have run before event `at`.
    pub(super) fn tainted_before(&self, at: EventRef) -> bool {
        self.tainted[at.block.index()]
            || (0..at.index).any(|index| {
                self.active
                    .get(&EventRef {
                        block: at.block,
                        index,
                    })
                    .copied()
                    .unwrap_or(false)
            })
    }

    /// Which of `asked` may be invalid just before event `at`. The answer
    /// holds no other bit, so the recorded question certifies every use.
    pub(super) fn invalid_members_at(&self, at: EventRef, asked: MemberMask) -> InvalidMembers {
        self.callback.observe_members(asked);
        let tainted = self.tainted_before(at);
        let mut maybe = self.policy.entry_invalid_members;
        if tainted {
            maybe |= self.policy.callback_member_writes;
        }
        InvalidMembers {
            maybe: maybe & asked,
            definitely: MemberMask::EMPTY,
        }
    }

    /// The current value of an SSA value (bottom until the solve reaches it).
    pub(super) fn resolve(&self, results: &Results, value: ValueId) -> Resolution {
        self.memo[value.index()].unwrap_or(Resolution {
            identities: IdentityMask::EMPTY,
            result: results.unknown,
            clean: true,
            star_clean: true,
        })
    }
}

/// Whether `node` is an operator over exact scalar constants alone (`-1.0`,
/// `2 ** 10`, `"a" + "b"`): `binary_operation_effects` and
/// `unary_operation_effects` give such an operation no Python dispatch
/// (inverting a `bool` excepted: it warns).
fn scalar_constant_operation(tree: &Tree, node: NodeId) -> bool {
    fn scalar(tree: &Tree, node: NodeId) -> bool {
        match tree.node(node) {
            Node::Constant { value } => matches!(
                value,
                Constant::Str(_)
                    | Constant::Bytes(_)
                    | Constant::Int(_)
                    | Constant::Float(_)
                    | Constant::Complex(..)
                    | Constant::True
                    | Constant::False
            ),
            _ => scalar_constant_operation(tree, node),
        }
    }
    match tree.node(node) {
        Node::UnaryOp { op, operand } => {
            let invert_bool = *op == ruff_python_ast::UnaryOp::Invert
                && matches!(
                    tree.node(*operand),
                    Node::Constant {
                        value: Constant::True | Constant::False
                    }
                );
            !invert_bool && scalar(tree, *operand)
        }
        Node::BinOp { left, right, .. } => scalar(tree, *left) && scalar(tree, *right),
        _ => false,
    }
}
