//! Source-declared import aliases and callable definitions whose publication
//! can be qualified by the closed program's binding and activation facts.

use std::collections::{BTreeMap, BTreeSet};

use crate::lexical::{AnnotationExecution, scope_declarations};
use crate::tree::{Node, NodeId, SourceKey, Tree};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModulePublications {
    pub leading_imports: BTreeMap<Box<str>, Box<str>>,
    pub functions: BTreeMap<Box<str>, SourceKey>,
    pub qualified_calls: BTreeMap<SourceKey, (Box<str>, Box<str>)>,
    pub module_getattr: bool,
}

impl ModulePublications {
    /// Collect publication candidates from a canonical source tree. Raw
    /// declarations cannot resolve class-private names at use sites.
    pub fn collect(tree: &Tree, has_star_import: bool) -> Self {
        if has_star_import {
            return Self {
                module_getattr: true,
                ..Self::default()
            };
        }
        let mut candidates = Candidates::new(tree);
        for node in tree.walk(Tree::ROOT) {
            candidates.observe(tree, node);
        }
        candidates.finish(tree)
    }
}

#[derive(Default)]
struct Candidates {
    facts: ModulePublications,
    invalid: BTreeSet<Box<str>>,
}

impl Candidates {
    fn new(tree: &Tree) -> Self {
        let mut candidates = Self::default();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            return candidates;
        };
        let mut leading = true;
        for &statement in body {
            match tree.node(statement) {
                Node::Import {
                    names,
                    is_lazy: false,
                } if leading => {
                    for &alias in names {
                        let Node::Alias { name, .. } = tree.node(alias) else {
                            unreachable!("import owns aliases");
                        };
                        let binding = tree.import_binding(alias);
                        if name.contains('.')
                            || candidates
                                .facts
                                .leading_imports
                                .insert(binding.into(), name.clone())
                                .is_some()
                        {
                            candidates.invalid.insert(binding.into());
                        }
                    }
                }
                Node::Expr { value } if matches!(tree.node(*value), Node::Constant { .. }) => {}
                Node::ImportFrom {
                    module: Some(module),
                    level: 0,
                    is_lazy: false,
                    ..
                } if module.as_ref() == "__future__" => {}
                node => {
                    leading = false;
                    if let Node::FunctionDef {
                        name,
                        is_async: false,
                        decorator_list,
                        type_params,
                        ..
                    } = node
                        && decorator_list.is_empty()
                        && type_params.is_empty()
                    {
                        candidates
                            .facts
                            .functions
                            .insert(name.clone(), tree.source_key(statement));
                    }
                }
            }
        }
        candidates
    }

    fn observe(&mut self, tree: &Tree, id: NodeId) {
        match tree.node(id) {
            Node::Global { names } => self.invalid.extend(names.iter().cloned()),
            Node::NamedExpr { target, .. } => {
                if let Node::Name { id, .. } = tree.node(*target) {
                    self.invalid.insert(id.clone());
                }
            }
            Node::Call { func, .. } if !self.facts.leading_imports.is_empty() => {
                if let Node::Attribute { value, attr, .. } = tree.node(*func)
                    && let Node::Name { id: binding, .. } = tree.node(*value)
                    && self.facts.leading_imports.contains_key(binding.as_ref())
                {
                    self.facts
                        .qualified_calls
                        .insert(tree.source_key(id), (binding.clone(), attr.clone()));
                }
            }
            _ => {}
        }
    }

    fn finish(mut self, tree: &Tree) -> ModulePublications {
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            return self.facts;
        };
        let mut bound = BTreeSet::new();
        for &statement in body {
            // Defaults and annotation binders can publish before a
            // declaration's STORE_NAME; use the conservative eager inventory.
            let declarations =
                scope_declarations(tree, &[statement], [], AnnotationExecution::Eager);
            for name in declarations.bound {
                if bound.contains(&name) {
                    self.invalid.insert(name);
                } else {
                    bound.insert(name);
                }
            }
        }
        self.facts.module_getattr =
            bound.contains("__getattr__") || self.invalid.contains("__getattr__");
        self.facts
            .leading_imports
            .retain(|name, _| !self.invalid.contains(name));
        self.facts
            .functions
            .retain(|name, _| !self.invalid.contains(name));
        self.facts
            .qualified_calls
            .retain(|_, (binding, _)| self.facts.leading_imports.contains_key(binding.as_ref()));
        self.facts
    }
}
