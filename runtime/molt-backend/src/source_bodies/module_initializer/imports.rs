//! Import statements consume source identities and registry decisions.

use super::{BodyRefusal, Emitter, Lowered};
use molt_discovery::catalog_generated::compiler_intrinsic_callable;
use molt_discovery::closed_world::scan::is_compiler_intrinsics_module;
use molt_discovery::{Node, NodeId, Position, SourceKey};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::simpleir_qualified_callable_runtime_symbol;
use molt_ir::{OpIR, OpKind};
use molt_python_identity::PythonIdentity;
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
    fn decide(self, name: &str, level: u32, fromlist: bool) -> ModuleImportDecision {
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
    name: Box<str>,
    level: u32,
    fromlist: bool,
    decision: ModuleImportDecision,
}

impl ImportDependency {
    pub(super) fn holds_under(&self, policy: ModuleImportPolicy<'_>) -> bool {
        policy.decide(&self.name, self.level, self.fromlist) == self.decision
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
        match tree.node(statement) {
            Node::Import {
                names,
                is_lazy: false,
            } => {
                for &alias in names {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        return Err(BodyRefusal::Statement);
                    };
                    if is_compiler_intrinsics_module(name) {
                        return Err(BodyRefusal::ImportDecision);
                    }
                    let mut value = self.import_value(alias, name, &[], 0, pos)?;
                    if asname.is_some() {
                        for attr in name.split('.').skip(1) {
                            value = self.import_member(value, None, attr, pos);
                        }
                    }
                    self.store_import_name(tree.import_binding(alias), value, position)?;
                }
            }
            Node::ImportFrom {
                module: imported,
                names,
                level,
                is_lazy: false,
            } => {
                if imported.as_deref() == Some("__future__")
                    && names.iter().any(|&alias| !matches!(tree.node(alias), Node::Alias { name, .. } if name.as_ref() == "annotations"))
                {
                    // Other feature flags must preserve their own compilation
                    // and code-object semantics before entering this owner.
                    return Err(BodyRefusal::ImportDecision);
                }
                if *level == 0
                    && imported
                        .as_deref()
                        .is_some_and(is_compiler_intrinsics_module)
                {
                    // The synthetic provider has no runtime module to import.
                    // Module initialization still owns literal resolver folding.
                    if self.module.is_some() && self.class_namespace.is_none() {
                        return Err(BodyRefusal::ImportDecision);
                    }
                    for &alias in names {
                        let Node::Alias { name, .. } = tree.node(alias) else {
                            return Err(BodyRefusal::Statement);
                        };
                        if name.as_ref() == "*" {
                            return Err(BodyRefusal::ImportDecision);
                        }
                        let value = self.intrinsic_member(name, pos)?;
                        self.store_import_name(tree.import_binding(alias), value, position)?;
                    }
                    return Ok(());
                }
                let mut fromlist = Vec::with_capacity(names.len());
                for &alias in names {
                    let Node::Alias { name, .. } = tree.node(alias) else {
                        return Err(BodyRefusal::Statement);
                    };
                    if name.as_ref() == "*"
                        && (self.module.is_none() || self.class_namespace.is_some())
                    {
                        return Err(BodyRefusal::ImportDecision);
                    }
                    fromlist.push(name.as_ref());
                }
                let value = self.import_value(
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
                        let provider = if *level == 0 {
                            imported.as_deref()
                        } else {
                            None
                        };
                        let member = self.import_member(value.clone(), provider, member, pos);
                        self.store_import_name(tree.import_binding(alias), member, position)?;
                    }
                }
            }
            _ => return Err(BodyRefusal::Statement),
        }
        Ok(())
    }

    fn intrinsic_member(&mut self, member: &str, pos: Option<Position>) -> Lowered<String> {
        let entry = match compiler_intrinsic_callable(member) {
            Some(PythonIdentity::INTRINSICS_REQUIRE) => RuntimeFn::RequireIntrinsicRuntime,
            Some(PythonIdentity::INTRINSICS_LOAD) => RuntimeFn::LoadIntrinsicRuntime,
            Some(PythonIdentity::INTRINSICS_RUNTIME_ACTIVE) => RuntimeFn::RuntimeActiveRuntime,
            // Keep the synthetic provider's inert binding for non-callable members.
            None => return Ok(self.value(OpIR::new(OpKind::ConstNone), pos).name),
            Some(_) => return Err(BodyRefusal::ImportDecision),
        };
        let mut op = OpIR::new(OpKind::BuiltinFunc);
        op.args = Some(vec![self.string(entry.symbol())]);
        op.s_value = Some(entry.symbol().to_owned());
        op.value = Some(entry.params() as i64);
        op.cold_mut().builtin_name = op.s_value.clone();
        Ok(self.value(op, pos).name)
    }

    fn store_import_name(&mut self, name: &str, value: String, pos: Position) -> Lowered<()> {
        if let Some(module) = self.module.clone() {
            self.store_source_name(&module, name, value, Some(pos));
            return Ok(());
        }
        self.store_callable_name(name, value, pos)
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
        site: NodeId,
        name: &str,
        members: &[&str],
        level: u32,
        pos: Option<Position>,
    ) -> Lowered<String> {
        let decision = self.module_imports.decide(name, level, !members.is_empty());
        self.used_module_imports.push(ImportDependency {
            site: self.tree.source_key(site),
            name: name.into(),
            level,
            fromlist: !members.is_empty(),
            decision,
        });
        let runtime = match decision {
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
        let globals = if level == 0 {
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
        Ok(self.runtime_call(runtime, [name, globals, none, fromlist, level], pos))
    }

    fn import_fixed_row(&mut self, row: &str, pos: Option<Position>) -> String {
        let slot = self.boxed_module_slot(row);
        self.emit_value(OpKind::ModuleImportClosed, [slot], pos)
    }
}
