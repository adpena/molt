//! The texts a program evaluates, by the call that evaluates them.
//!
//! This adapter feeds [`evaluated_texts`] from a settled demand solve and
//! hands the texts back as sources of the next solve. The switch to
//! demand-driven discovery deletes it (`docs/design/rust_compiler_pipeline.md`,
//! "Text that a call evaluates").

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::evaluated_text::{
    InitialNames, Miss, MissCause, TextArguments, TextMode, evaluated_texts,
};
use super::program::{DemandDiscovery, ModuleId, ProgramSource, SourceIdentity};
use crate::PythonString;
use crate::facts::result::Results;
use crate::tree::{Node, NodeId, SourceKey, Tree};
use crate::value::Scalar;

/// One `eval` or `exec` call in a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSite {
    pub call: NodeId,
    pub mode: TextMode,
    /// The function whose own body holds the call.
    pub function: Option<NodeId>,
}

/// Every call that names the `eval` or `exec` builtin when the module starts.
pub(super) fn text_sites(tree: &Tree) -> Vec<TextSite> {
    let nodes = tree.walk(Tree::ROOT);
    let named = |call: &NodeId| match tree.node(*call) {
        Node::Call { func, .. } => match tree.node(*func) {
            Node::Name { id, .. } => matches!(&**id, "eval" | "exec"),
            _ => false,
        },
        _ => false,
    };
    let calls: Vec<NodeId> = nodes.into_iter().filter(named).collect();
    if calls.is_empty() {
        return Vec::new();
    }
    let names = InitialNames::of(tree);
    calls
        .into_iter()
        .filter_map(|call| {
            let mode = names.text_call(tree, call)?;
            let mut owner = tree.parent(call);
            while let Some(id) = owner
                && !matches!(
                    tree.node(id),
                    Node::FunctionDef { .. }
                        | Node::ClassDef { .. }
                        | Node::Lambda { .. }
                        | Node::Module { .. }
                )
            {
                owner = tree.parent(id);
            }
            Some(TextSite {
                call,
                mode,
                function: owner.filter(|&id| matches!(tree.node(id), Node::FunctionDef { .. })),
            })
        })
        .collect()
}

/// What the build predicts for one site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteTexts {
    pub mode: TextMode,
    pub texts: BTreeSet<PythonString>,
    /// Why a call has no predicted text, by the module of the cause.
    pub misses: BTreeSet<(ModuleId, Miss)>,
}

/// The sites of every reached module. Rows only grow within one discovery.
#[derive(Default)]
pub struct ProgramTexts {
    sites: BTreeMap<(ModuleId, SourceKey), SiteTexts>,
    modules: BTreeSet<ModuleId>,
    calls: BTreeSet<(ModuleId, SourceKey, ModuleId, SourceKey)>,
}

impl ProgramTexts {
    pub fn sites(&self) -> &BTreeMap<(ModuleId, SourceKey), SiteTexts> {
        &self.sites
    }

    /// Add what a settled solve reaches and an earlier one did not.
    pub fn extend<'s>(
        &mut self,
        demand: &DemandDiscovery,
        source: impl Fn(ModuleId) -> (SourceIdentity<&'s str>, &'s ProgramSource),
    ) {
        let mut results = Results::default();
        for &id in demand.modules.keys() {
            // A call inside a text has no stable owner yet: every text has the
            // file name `<string>`, so the runtime cannot tell two apart.
            let (SourceIdentity::Module(_), source) = source(id) else {
                continue;
            };
            if !self.modules.insert(id) {
                continue;
            }
            let tree = source.tree();
            for site in source.text_sites() {
                let mut row = SiteTexts {
                    mode: site.mode,
                    texts: BTreeSet::new(),
                    misses: BTreeSet::new(),
                };
                let Node::Call { args, .. } = tree.node(site.call) else {
                    unreachable!("a text site is a call")
                };
                if source.future_annotations() {
                    // The runtime has no body with the flag of the caller.
                    let span = tree.source_key(site.call);
                    let cause = MissCause::InheritedFuture;
                    row.misses.insert((id, Miss { span, cause }));
                } else if let Some(&text) = args.first() {
                    let text = results.expression(tree, text, None);
                    if let Some(Scalar::Str(text)) =
                        results.get(text).value.as_ref().map(|text| &text.0)
                    {
                        row.texts.insert(text.clone());
                    }
                }
                self.sites.insert((id, tree.source_key(site.call)), row);
            }
        }
        let mut fresh: BTreeMap<ModuleId, Vec<(SourceKey, ModuleId, SourceKey)>> = BTreeMap::new();
        for (&(module, function), callers) in &demand.text_callers {
            for &(caller, call) in callers {
                if self.calls.insert((caller, call, module, function)) {
                    fresh
                        .entry(caller)
                        .or_default()
                        .push((call, module, function));
                }
            }
        }
        for (caller, calls) in fresh {
            let (identity, caller_source) = source(caller);
            let caller_tree = caller_source.tree();
            let nodes: HashMap<SourceKey, NodeId> = caller_tree
                .walk(Tree::ROOT)
                .into_iter()
                .filter(|&id| matches!(caller_tree.node(id), Node::Call { .. }))
                .map(|id| (caller_tree.source_key(id), id))
                .collect();
            for (call, module, function) in calls {
                self.evaluate(
                    &mut results,
                    (
                        caller,
                        identity,
                        caller_tree,
                        nodes.get(&call).copied(),
                        call,
                    ),
                    (module, source(module).1, function),
                );
            }
        }
    }

    fn evaluate(
        &mut self,
        results: &mut Results,
        (caller, caller_identity, caller_tree, node, call): (
            ModuleId,
            SourceIdentity<&str>,
            &Tree,
            Option<NodeId>,
            SourceKey,
        ),
        (module, source, function): (ModuleId, &ProgramSource, SourceKey),
    ) {
        let tree = source.tree();
        let arguments = match caller_identity {
            SourceIdentity::Module(_) => node
                .and_then(|node| call_arguments(results, caller_tree, node))
                .ok_or(MissCause::UnknownValue),
            SourceIdentity::Text(_) => Err(MissCause::InText),
        };
        let owner = tree.walk(Tree::ROOT).into_iter().find(|&id| {
            matches!(tree.node(id), Node::FunctionDef { .. }) && tree.source_key(id) == function
        });
        let Some(owner) = owner else { return };
        if source.future_annotations() {
            return;
        }
        let sites = source
            .text_sites()
            .iter()
            .filter(|site| site.function == Some(owner))
            .map(|site| (module, tree.source_key(site.call)));
        let arguments = match arguments {
            Ok(arguments) => arguments,
            Err(cause) => {
                for site in sites {
                    self.miss(site, [(caller, Miss { span: call, cause })]);
                }
                return;
            }
        };
        let found = evaluated_texts(results, tree, &InitialNames::of(tree), owner, &arguments);
        for (site, _, text) in found.texts {
            if let Some(row) = self.sites.get_mut(&(module, tree.source_key(site))) {
                row.texts.insert(text);
            }
        }
        for site in sites {
            self.miss(site, found.misses.iter().map(|&miss| (module, miss)));
        }
    }

    fn miss(
        &mut self,
        site: (ModuleId, SourceKey),
        misses: impl IntoIterator<Item = (ModuleId, Miss)>,
    ) {
        if let Some(row) = self.sites.get_mut(&site) {
            row.misses.extend(misses);
        }
    }
}

/// The argument values, or `None` for a call that unpacks a value.
fn call_arguments(results: &mut Results, tree: &Tree, call: NodeId) -> Option<TextArguments> {
    let Node::Call { args, keywords, .. } = tree.node(call) else {
        return None;
    };
    let mut arguments = TextArguments::default();
    for &arg in args {
        if matches!(tree.node(arg), Node::Starred { .. }) {
            return None;
        }
        arguments
            .positional
            .push(results.expression(tree, arg, None));
    }
    for &keyword in keywords {
        let Node::Keyword {
            arg: Some(name),
            value,
        } = tree.node(keyword)
        else {
            return None;
        };
        arguments
            .keywords
            .push((name.clone(), results.expression(tree, *value, None)));
    }
    Some(arguments)
}
