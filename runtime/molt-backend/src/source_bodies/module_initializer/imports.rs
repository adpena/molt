//! Import statements consume source identities and registry decisions.

use super::{BodyRefusal, Emitter, Lowered};
use molt_discovery::catalog_generated::compiler_intrinsic_callable;
use molt_discovery::closed_world::scan::is_compiler_intrinsics_module;
use molt_discovery::tree::ImportMode;
use molt_discovery::{Node, NodeId, Position, SourceKey};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::simpleir_qualified_callable_runtime_symbol;
use molt_ir::{OpIR, OpKind};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImportHook {
    Canonical,
    ObserveFrame,
}

#[derive(Clone, Copy)]
pub enum FixedImportRow {
    NoPath,
    MayExposePath,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModuleImportDecision {
    Deferred,
    LiveHook,
    Transaction,
    Fixed { prepare_fromlist: bool },
}

/// The current registry's closed import lanes and active hook policy.
/// Relative statements always execute the live package-anchor protocol.
#[derive(Clone, Copy)]
pub struct ModuleImportPolicy<'a> {
    pub fixed_rows: &'a BTreeMap<&'a str, FixedImportRow>,
    pub hook: ImportHook,
}

impl ModuleImportPolicy<'_> {
    fn decide(
        self,
        mode: ImportMode,
        name: &str,
        level: u32,
        fromlist: bool,
    ) -> ModuleImportDecision {
        if mode == ImportMode::Deferred {
            return ModuleImportDecision::Deferred;
        }
        if matches!(self.hook, ImportHook::ObserveFrame) {
            return ModuleImportDecision::LiveHook;
        }
        if level == 0
            && !name.is_empty()
            && let Some(row) = self.fixed_rows.get(name)
            && (fromlist || self.fixed_rows.contains_key(plain_import_root(name)))
        {
            return ModuleImportDecision::Fixed {
                prepare_fromlist: fromlist && matches!(row, FixedImportRow::MayExposePath),
            };
        }
        ModuleImportDecision::Transaction
    }
}

fn plain_import_root(name: &str) -> &str {
    name.split_once('.').map_or(name, |(root, _)| root)
}

#[derive(Clone)]
pub(in crate::source_bodies) struct ImportDependency {
    pub(super) site: SourceKey,
    mode: ImportMode,
    name: Box<str>,
    level: u32,
    fromlist: bool,
    decision: ModuleImportDecision,
}

impl ImportDependency {
    pub(super) fn holds_under(&self, policy: ModuleImportPolicy<'_>) -> bool {
        policy.decide(self.mode, &self.name, self.level, self.fromlist) == self.decision
    }
}

impl Emitter<'_> {
    pub(in crate::source_bodies) fn import_statement(
        &mut self,
        statement: NodeId,
        position: Position,
    ) -> Lowered<()> {
        let tree = self.tree;
        let pos = Some(position);
        let mode = ImportMode::of(tree.node(statement))
            .ok_or_else(|| BodyRefusal::syntax(tree, statement))?;
        match tree.node(statement) {
            Node::Import { names, .. } => {
                for &alias in names {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        return Err(BodyRefusal::syntax(tree, alias));
                    };
                    self.import_binding(alias, |emitter| {
                        let mut value = emitter.import_value(mode, alias, name, &[], 0, pos)?;
                        if asname.is_some() {
                            for attr in name.split('.').skip(1) {
                                value = emitter.import_member(value, None, attr, pos);
                            }
                        }
                        emitter.store_declaration(
                            alias,
                            tree.import_binding(alias),
                            value,
                            position,
                        )
                    });
                }
            }
            Node::ImportFrom {
                module: imported,
                names,
                level,
                ..
            } => {
                if imported.as_deref() == Some("__future__")
                    && names.iter().any(|&alias| !matches!(tree.node(alias), Node::Alias { name, .. } if name.as_ref() == "annotations"))
                {
                    // Other feature flags must preserve their own compilation
                    // and code-object semantics before entering this owner.
                    return Err(BodyRefusal::ImportDecision);
                }
                if mode == ImportMode::Ordinary
                    && *level == 0
                    && imported
                        .as_deref()
                        .is_some_and(is_compiler_intrinsics_module)
                {
                    // The provider is synthetic in every scope. Publish ordinary
                    // bindings so later reads observe replacement and deletion.
                    for &alias in names {
                        let Node::Alias { name, .. } = tree.node(alias) else {
                            return Err(BodyRefusal::syntax(tree, alias));
                        };
                        if name.as_ref() == "*" {
                            return Err(BodyRefusal::ImportDecision);
                        }
                        self.import_binding(alias, |emitter| {
                            let value = emitter.intrinsic_member(name, pos)?;
                            emitter.store_declaration(
                                alias,
                                tree.import_binding(alias),
                                value,
                                position,
                            )
                        });
                    }
                    return Ok(());
                }
                let mut fromlist = Vec::with_capacity(names.len());
                for &alias in names {
                    let Node::Alias { name, .. } = tree.node(alias) else {
                        return Err(BodyRefusal::syntax(tree, alias));
                    };
                    if name.as_ref() == "*"
                        && (self.module.is_none()
                            || self.module_name.is_none()
                            || self.class_namespace.is_some())
                    {
                        return Err(BodyRefusal::ImportDecision);
                    }
                    fromlist.push(name.as_ref());
                }
                let value = self.import_value(
                    mode,
                    statement,
                    imported.as_deref().unwrap_or(""),
                    &fromlist,
                    *level,
                    pos,
                )?;
                for (&alias, member) in names.iter().zip(fromlist) {
                    if member == "*" {
                        let module = self.module.clone().expect("admitted module star import");
                        self.emit_effect(OpKind::ModuleImportStar, [value.clone(), module], pos);
                    } else {
                        let provider = if mode == ImportMode::Ordinary && *level == 0 {
                            imported.as_deref()
                        } else {
                            None
                        };
                        self.import_binding(alias, |emitter| {
                            let member =
                                emitter.import_member(value.clone(), provider, member, pos);
                            emitter.store_declaration(
                                alias,
                                tree.import_binding(alias),
                                member,
                                position,
                            )
                        });
                    }
                }
            }
            Node::Module { .. }
            | Node::FunctionDef { .. }
            | Node::ClassDef { .. }
            | Node::Return { .. }
            | Node::Delete { .. }
            | Node::Assign { .. }
            | Node::TypeAlias { .. }
            | Node::AugAssign { .. }
            | Node::AnnAssign { .. }
            | Node::For { .. }
            | Node::While { .. }
            | Node::If { .. }
            | Node::With { .. }
            | Node::Match { .. }
            | Node::Raise { .. }
            | Node::Try { .. }
            | Node::Assert { .. }
            | Node::Global { .. }
            | Node::Nonlocal { .. }
            | Node::Expr { .. }
            | Node::Pass
            | Node::Break
            | Node::Continue
            | expressions!()
            | auxiliary!()
            | patterns!()
            | type_parameters!() => return Err(BodyRefusal::syntax(tree, statement)),
        }
        Ok(())
    }

    // A from-list shares one module transaction, but each binding has its
    // own storage decision and a plain import has one transaction per alias.
    fn import_binding(&mut self, alias: NodeId, emit: impl FnOnce(&mut Self) -> Lowered<()>) {
        if let Err(cause) = emit(self) {
            self.record_failure(alias, cause);
        }
    }

    fn intrinsic_member(&mut self, member: &str, pos: Option<Position>) -> Lowered<String> {
        let Some(binding) = compiler_intrinsic_callable(member) else {
            // Non-callable members have the inert value in discovery too.
            return Ok(self.value(OpIR::new(OpKind::ConstNone), pos).name);
        };
        let entry = RuntimeFn::from_symbol(binding.symbol)
            .filter(|entry| entry.callable().is_some())
            .ok_or(BodyRefusal::CallBinding)?;
        let mut op = OpIR::new(OpKind::BuiltinFunc);
        op.args = Some(vec![self.string(entry.symbol())]);
        op.s_value = Some(entry.symbol().to_owned());
        op.value = Some(entry.params() as i64);
        op.cold_mut().builtin_name = op.s_value.clone();
        Ok(self.value(op, pos).name)
    }

    fn import_member(
        &mut self,
        module: String,
        provider: Option<&str>,
        name: &str,
        pos: Option<Position>,
    ) -> String {
        let mut op = OpIR::new(OpKind::ModuleImportFrom);
        if let Some(entry) =
            provider.and_then(|module| simpleir_qualified_callable_runtime_symbol(module, name))
        {
            op.cold_mut().runtime_symbol = Some(entry);
        }
        op.runtime_requirement_bits = super::simpleir_runtime_attribute_requirements(name).bits();
        op.args = Some(vec![module, self.string(name)]);
        self.value(op, pos).name
    }

    fn import_value(
        &mut self,
        mode: ImportMode,
        site: NodeId,
        name: &str,
        members: &[&str],
        level: u32,
        pos: Option<Position>,
    ) -> Lowered<String> {
        let decision = self
            .module_imports
            .decide(mode, name, level, !members.is_empty());
        self.used_module_imports.push(ImportDependency {
            site: self.tree.source_key(site),
            mode,
            name: name.into(),
            level,
            fromlist: !members.is_empty(),
            decision,
        });
        let runtime = match decision {
            ModuleImportDecision::Deferred => RuntimeFn::ImportlibLazyStatement,
            ModuleImportDecision::LiveHook => RuntimeFn::ImportlibImportStatement,
            ModuleImportDecision::Transaction => RuntimeFn::ImportlibImportTransaction,
            ModuleImportDecision::Fixed { prepare_fromlist } => {
                let mut result = self.import_fixed_row(name, pos);
                let root = plain_import_root(name);
                if members.is_empty() && root != name {
                    result = self.import_fixed_row(root, pos);
                }
                if prepare_fromlist {
                    let name = self.string(name);
                    let members = self.load_tuple(site, pos)?;
                    self.runtime_call(
                        RuntimeFn::ImportlibPrepareFromlist,
                        [name, result.clone(), members],
                        pos,
                    );
                }
                return Ok(result);
            }
        };
        let name = self.string(name);
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let globals = if level == 0 && mode == ImportMode::Ordinary {
            none.clone()
        } else {
            self.runtime_call(RuntimeFn::GlobalsBuiltin, [], pos)
        };
        let fromlist = if members.is_empty() {
            none.clone()
        } else {
            self.load_tuple(site, pos)?
        };
        let level = self.int(i64::from(level));
        // Explicit declarations are admitted only in the module scope.
        let locals = if mode == ImportMode::Deferred {
            globals.clone()
        } else {
            none
        };
        Ok(self.runtime_call(runtime, [name, globals, locals, fromlist, level], pos))
    }

    fn import_fixed_row(&mut self, row: &str, pos: Option<Position>) -> String {
        let slot = self.boxed_module_slot(row);
        self.emit_value(OpKind::ModuleImportClosed, [slot], pos)
    }
}
