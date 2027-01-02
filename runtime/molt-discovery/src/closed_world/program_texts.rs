//! The texts a program evaluates, by the call that evaluates them.
//!
//! [`ProgramTexts`] feeds [`evaluated_texts`] from a settled demand solve and
//! hands the texts back as sources of the next solve. The switch to
//! demand-driven discovery deletes that type (`docs/design/rust_compiler_pipeline.md`,
//! "Text that a call evaluates").

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::evaluated_text::{
    InitialNames, Miss, MissCause, TextArguments, TextMode, evaluated_texts, is_function_local,
};
use super::program::{DemandDiscovery, ModuleId, ProgramSource, SourceIdentity};
use super::transfer::SourceOrigin;
use crate::PythonString;
use crate::catalog_generated::canonical_import_identity;
use crate::facts::result::Results;
use crate::flow::solve::SourceId;
use crate::tree::{Constant, Node, NodeId, SourceKey, Tree};
use crate::value::Scalar;
use molt_python_identity::PythonIdentity;

/// One `eval` or `exec` call in a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSite {
    pub call: NodeId,
    pub mode: TextMode,
    pub owner: TextOwner,
}

/// The body that holds the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextOwner {
    Function(NodeId),
    Lambda,
    /// The body of a module or of a class.
    Module,
}

impl TextSite {
    pub fn function(&self) -> Option<NodeId> {
        match self.owner {
            TextOwner::Function(function) => Some(function),
            TextOwner::Lambda | TextOwner::Module => None,
        }
    }

    /// The text that the call spells, or `None` if the program computes it.
    pub fn literal(&self, results: &mut Results, tree: &Tree) -> Option<PythonString> {
        let Node::Call { args, .. } = tree.node(self.call) else {
            unreachable!("a text site is a call")
        };
        let text = results.expression(tree, *args.first()?, None);
        match results.get(text).value.as_ref().map(|text| &text.0) {
            Some(Scalar::Str(text)) => Some(text.clone()),
            _ => None,
        }
    }

    /// Why the build evaluates nothing for a call whose text is no literal.
    pub fn unevaluated(&self, origin: SourceOrigin) -> Option<MissCause> {
        match (self.owner, origin) {
            (TextOwner::Function(_), SourceOrigin::PinnedLibrary) => None,
            (TextOwner::Function(_), SourceOrigin::Program) => Some(MissCause::ProgramFunction),
            (TextOwner::Lambda, _) => Some(MissCause::Lambda),
            (TextOwner::Module, _) => Some(MissCause::ModuleBody),
        }
    }
}

/// A module or a text of the program.
#[derive(Clone, Copy)]
pub struct TextSource<'s> {
    pub identity: SourceIdentity<&'s str>,
    pub origin: SourceOrigin,
    pub source: &'s ProgramSource,
}

/// A live call that can run a function with an `eval` or `exec` call in it.
/// Both nodes belong to the source that the search gave under the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextCaller {
    pub function: (SourceId, NodeId),
    pub call: (SourceId, NodeId),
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
                owner: match owner {
                    Some(id) if matches!(tree.node(id), Node::FunctionDef { .. }) => {
                        TextOwner::Function(id)
                    }
                    Some(id) if matches!(tree.node(id), Node::Lambda { .. }) => TextOwner::Lambda,
                    _ => TextOwner::Module,
                },
            })
        })
        .collect()
}

/// Every other place where the source spells `eval` or `exec` and may get the
/// builtin. Only a variable of a function is certainly another value; what
/// nothing decides is [`MissCause::Unproven`]. A name that a program computes,
/// as in `getattr(builtins, "ex" + "ec")`, is not here.
pub(super) fn indirect_reads(
    tree: &Tree,
    sites: &[TextSite],
) -> Vec<(NodeId, TextMode, MissCause)> {
    let mode = |name: &str| match name {
        "eval" => Some(TextMode::Eval),
        "exec" => Some(TextMode::Exec),
        _ => None,
    };
    let literal = |id: NodeId| match tree.node(id) {
        Node::Constant {
            value: Constant::Str(text),
            ..
        } => text.as_utf8().and_then(mode),
        _ => None,
    };
    let nodes = tree.walk(Tree::ROOT);
    let spelled = nodes.iter().any(|&id| match tree.node(id) {
        Node::Name { id, .. } => mode(id).is_some(),
        Node::Attribute { attr, .. } => mode(attr).is_some(),
        Node::Alias { name, .. } => mode(name).is_some(),
        Node::Constant { .. } => literal(id).is_some(),
        _ => false,
    });
    if !spelled {
        return Vec::new();
    }
    let called: BTreeSet<NodeId> = sites
        .iter()
        .filter_map(|site| match tree.node(site.call) {
            Node::Call { func, .. } => Some(*func),
            _ => None,
        })
        .collect();
    let mut builtins = BTreeSet::from(["__builtins__"]);
    for &id in &nodes {
        if let Node::Import { names, .. } = tree.node(id) {
            builtins.extend(names.iter().filter_map(|&alias| {
                let Node::Alias { name, .. } = tree.node(alias) else {
                    return None;
                };
                (canonical_import_identity(name) == Some(PythonIdentity::BUILTINS_MODULE))
                    .then(|| tree.import_binding(alias))
            }));
        }
    }
    let names = InitialNames::of(tree);
    let mut reads = Vec::new();
    for id in nodes {
        match tree.node(id) {
            Node::Name { id: name, ctx }
                if *ctx == crate::tree::Ctx::Load && !called.contains(&id) =>
            {
                if let Some(mode) = mode(name)
                    && !is_function_local(tree, id, name)
                {
                    let cause = match names.text_builtin(name) {
                        Some(_) => MissCause::Indirect,
                        None => MissCause::Unproven,
                    };
                    reads.push((id, mode, cause));
                }
            }
            Node::Attribute { value, attr, ctx } if *ctx == crate::tree::Ctx::Load => {
                let cause = match tree.node(*value) {
                    Node::Name { id: owner, .. } if builtins.contains(&**owner) => {
                        MissCause::Indirect
                    }
                    _ => MissCause::Unproven,
                };
                reads.extend(mode(attr).map(|mode| (id, mode, cause)));
            }
            // The mode of `compile` is a word, not a name.
            Node::Call { func, args, .. } => {
                if let Node::Name { id, .. } = tree.node(*func)
                    && names.is_compile(id)
                {
                    continue;
                }
                reads.extend(
                    args.iter()
                        .filter_map(|&arg| Some((arg, literal(arg)?, MissCause::Unproven))),
                );
            }
            Node::Subscript { slice, .. } => {
                reads.extend(literal(*slice).map(|mode| (*slice, mode, MissCause::Unproven)));
            }
            Node::ImportFrom { module, names, .. }
                if module.as_deref().and_then(canonical_import_identity)
                    == Some(PythonIdentity::BUILTINS_MODULE) =>
            {
                for &alias in names {
                    if let Node::Alias { name, .. } = tree.node(alias) {
                        reads.extend(mode(name).map(|mode| (alias, mode, MissCause::Indirect)));
                    }
                }
            }
            _ => {}
        }
    }
    reads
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
        source: impl Fn(ModuleId) -> TextSource<'s>,
    ) {
        let mut results = Results::default();
        let mut names: BTreeMap<ModuleId, InitialNames> = BTreeMap::new();
        for &id in demand.modules.keys() {
            if !self.modules.insert(id) {
                continue;
            }
            let TextSource {
                identity,
                origin,
                source,
            } = source(id);
            let tree = source.tree();
            for (read, mode, cause) in indirect_reads(tree, source.text_sites()) {
                let span = tree.source_key(read);
                let row = SiteTexts {
                    mode,
                    texts: BTreeSet::new(),
                    misses: BTreeSet::from([(id, Miss { span, cause })]),
                };
                self.sites.insert((id, span), row);
            }
            for site in source.text_sites() {
                let mut row = SiteTexts {
                    mode: site.mode,
                    texts: BTreeSet::new(),
                    misses: BTreeSet::new(),
                };
                let literal = site.literal(&mut results, tree);
                let cause = match (identity, literal) {
                    // Every text has the file name `<string>`, so the runtime
                    // cannot tell the calls of two texts apart.
                    (SourceIdentity::Text(_), _) => Some(MissCause::InText),
                    // The runtime has no body with the flag of the caller.
                    _ if source.future_annotations() => Some(MissCause::InheritedFuture),
                    (SourceIdentity::Module(_), Some(text)) => {
                        row.texts.insert(text);
                        None
                    }
                    (SourceIdentity::Module(_), None) => site.unevaluated(origin),
                };
                if let Some(cause) = cause {
                    let span = tree.source_key(site.call);
                    row.misses.insert((id, Miss { span, cause }));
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
            let TextSource {
                identity,
                source: caller_source,
                ..
            } = source(caller);
            let caller_tree = caller_source.tree();
            let nodes: HashMap<SourceKey, NodeId> = caller_tree
                .walk(Tree::ROOT)
                .into_iter()
                .filter(|&id| matches!(caller_tree.node(id), Node::Call { .. }))
                .map(|id| (caller_tree.source_key(id), id))
                .collect();
            for (call, module, function) in calls {
                let body = source(module).source;
                let names = names
                    .entry(module)
                    .or_insert_with(|| InitialNames::of(body.tree()));
                self.evaluate(
                    &mut results,
                    (
                        caller,
                        identity,
                        caller_tree,
                        nodes.get(&call).copied(),
                        call,
                    ),
                    (module, body, names, function),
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
        (module, source, names, function): (ModuleId, &ProgramSource, &InitialNames, SourceKey),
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
            .filter(|site| site.function() == Some(owner))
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
        let found = evaluated_texts(results, tree, names, owner, &arguments);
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
pub fn call_arguments(results: &mut Results, tree: &Tree, call: NodeId) -> Option<TextArguments> {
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
