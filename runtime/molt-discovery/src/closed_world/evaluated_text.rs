//! The texts a pinned library body gives to `eval` and `exec`.
//!
//! `docs/design/rust_compiler_pipeline.md`, "Text that a call evaluates", owns
//! this contract. The walker follows the statements of one function for known
//! arguments and lists each text that reaches a site. [`Results`] owns every
//! expression rule; the walker answers names, calls and container contents.
//!
//! Nothing here is a proof. A run compares the whole text, so a wrong or
//! missing text is only a refusal. An import alias and a builtin are therefore
//! assumed to hold their initial value.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use molt_obj_model::unicode::UnicodeData;
use molt_python_identity::{PythonIdentity, builtin_identity};
use ruff_python_ast::{CmpOp, Operator};

use crate::PythonString;
use crate::catalog_generated::canonical_import_identity;
use crate::facts::result::{Kind, ResultId, Results};
use crate::facts::text::StringMethod;
use crate::facts::truth::FactLookup;
use crate::tree::{Node, NodeId, SourceKey, Tree};
use crate::value::{PyInt, Scalar};

/// Expressions and sequence elements that one call may produce, on all paths.
const MAX_STEPS: usize = 50_000;
/// The bytes of text that one step pays for.
const STEP_BYTES: usize = 64;
const MAX_PATHS: usize = 256;
const MAX_TEXTS: usize = 8;

/// How the source text is parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TextMode {
    Eval,
    Exec,
}

impl TextMode {
    /// The builtin that parses a text this way.
    pub fn name(self) -> &'static str {
        match self {
            TextMode::Eval => "eval",
            TextMode::Exec => "exec",
        }
    }
}

/// Why the build has no text for a call. A site whose text the build knows can
/// still miss: another call of its function, or a body the compiler refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MissCause {
    /// The text depends on a value the build does not know.
    UnknownValue,
    /// The call needs more than [`MAX_STEPS`] steps. A value is one step, and
    /// so are [`STEP_BYTES`] bytes of text.
    Steps,
    /// The body has more than [`MAX_PATHS`] paths.
    Paths,
    /// One call gives more than [`MAX_TEXTS`] texts.
    Texts,
    /// The body holds a statement the walker does not follow.
    Statement,
    /// The text inherits `from __future__ import annotations` of its caller.
    InheritedFuture,
    /// A text makes the call. Each such text could make another.
    InText,
    /// A function outside the pinned library computes the text. The build
    /// never evaluates such a function.
    ProgramFunction,
    /// The text of a call in a lambda is not a literal.
    Lambda,
    /// The text of a call outside a function is not a literal.
    ModuleBody,
    /// `eval` or `exec` is read as a value: an alias, an argument or an
    /// attribute of `builtins`. The build does not follow the value.
    Indirect,
    /// The value read here may be the builtin, and nothing proves that it is
    /// not: a name that the module also binds, an attribute of another owner,
    /// or the literal name in a call or a subscript.
    Unproven,
    /// No reached call gives the function its arguments.
    NoCall,
}

/// A miss and the source range that caused it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Miss {
    pub span: SourceKey,
    pub cause: MissCause,
}

/// The texts of one call of a function, by the call that evaluates them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvaluatedTexts {
    pub texts: BTreeSet<(NodeId, TextMode, PythonString)>,
    pub misses: BTreeSet<Miss>,
}

/// The arguments of the call. An unknown argument is `results.unknown`.
#[derive(Clone, Debug, Default)]
pub struct TextArguments {
    pub positional: Vec<ResultId>,
    pub keywords: Vec<(Box<str>, ResultId)>,
}

/// The initial value of each name a module binds.
pub struct InitialNames {
    names: HashMap<Box<str>, Option<PythonIdentity>>,
}

impl InitialNames {
    /// A name with one binding, an import of a module the catalog knows, has
    /// that module's identity. Every other binding is unknown.
    pub fn of(tree: &Tree) -> Self {
        let mut names: HashMap<Box<str>, Option<PythonIdentity>> = HashMap::new();
        let mut bind = |name: &str, identity| {
            names
                .entry(name.into())
                .and_modify(|known| *known = None)
                .or_insert(identity);
        };
        scope_bindings(tree, vec![Tree::ROOT], &mut bind);
        for id in tree.walk(Tree::ROOT) {
            if let Node::Global { names } = tree.node(id) {
                for name in names {
                    bind(name, None);
                }
            }
        }
        Self { names }
    }

    /// How `call` parses its text, when it names `eval` or `exec`.
    pub(super) fn text_call(&self, tree: &Tree, call: NodeId) -> Option<TextMode> {
        let Node::Call { func, .. } = tree.node(call) else {
            return None;
        };
        let Node::Name { id, .. } = tree.node(*func) else {
            return None;
        };
        self.text_builtin(id)
    }

    /// The builtin that `name` holds when the module starts.
    pub(super) fn text_builtin(&self, name: &str) -> Option<TextMode> {
        text_mode(self.identity(name))
    }

    /// Whether `name` holds the builtin `compile` when the module starts.
    pub(super) fn is_compile(&self, name: &str) -> bool {
        self.identity(name) == Some(PythonIdentity::BUILTIN_COMPILE)
    }

    fn identity(&self, name: &str) -> Option<PythonIdentity> {
        match self.names.get(name) {
            Some(identity) => *identity,
            None => builtin_identity(name).map(|(identity, _)| identity),
        }
    }
}

/// Each name that the scope of `pending` binds, with the module it imports.
/// A nested function, class or comprehension binds only its own name here.
fn scope_bindings(
    tree: &Tree,
    mut pending: Vec<NodeId>,
    bind: &mut dyn FnMut(&str, Option<PythonIdentity>),
) {
    while let Some(id) = pending.pop() {
        match tree.node(id) {
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => bind(name, None),
            Node::Name { id: name, ctx } if *ctx != crate::tree::Ctx::Load => bind(name, None),
            Node::Import { names, .. } => {
                for &alias in names {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        continue;
                    };
                    let whole = asname.is_some() || !name.contains('.');
                    let identity = whole.then(|| canonical_import_identity(name)).flatten();
                    bind(tree.import_binding(alias), identity);
                }
            }
            Node::ImportFrom { names, .. } => {
                for &alias in names {
                    bind(tree.import_binding(alias), None);
                }
            }
            Node::ExceptHandler { name, .. } => {
                if let Some(name) = name {
                    bind(name, None);
                }
            }
            Node::Lambda { .. }
            | Node::GeneratorExp { .. }
            | Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. } => continue,
            _ => {}
        }
        if !matches!(
            tree.node(id),
            Node::FunctionDef { .. } | Node::ClassDef { .. }
        ) {
            pending.extend(tree.children(id));
        }
    }
}

/// Whether the read of `name` at `read` is certainly a variable of a function
/// around it. A default or a decorator belongs to the scope outside.
pub(super) fn is_function_local(tree: &Tree, read: NodeId, name: &str) -> bool {
    let mut inner = read;
    while let Some(scope) = tree.parent(inner) {
        let (args, body): (NodeId, &[NodeId]) = match tree.node(scope) {
            Node::FunctionDef { args, body, .. } => (*args, body),
            Node::Lambda { args, body } => (*args, std::slice::from_ref(body)),
            _ => {
                inner = scope;
                continue;
            }
        };
        if body.contains(&inner) {
            let mut local = tree
                .children(args)
                .into_iter()
                .any(|id| matches!(tree.node(id), Node::Arg { arg, .. } if &**arg == name));
            let mut outside = false;
            scope_bindings(tree, body.to_vec(), &mut |bound, _| local |= bound == name);
            for id in body.iter().flat_map(|&root| tree.walk(root)) {
                if let Node::Global { names } | Node::Nonlocal { names } = tree.node(id) {
                    outside |= names.iter().any(|outer| &**outer == name);
                }
            }
            if local && !outside {
                return true;
            }
        }
        inner = scope;
    }
    false
}

/// The builtin a call of `eval` or `exec` names, when no binding shadows it.
fn text_mode(identity: Option<PythonIdentity>) -> Option<TextMode> {
    match identity? {
        PythonIdentity::BUILTIN_EVAL => Some(TextMode::Eval),
        PythonIdentity::BUILTIN_EXEC => Some(TextMode::Exec),
        _ => None,
    }
}

/// What a name holds: a value, or a container whose contents may change.
#[derive(Clone, Copy)]
enum Binding {
    Value(ResultId),
    Object(usize),
}

/// How a statement list ends.
enum Flow {
    Next,
    Break,
    Continue,
    Return,
}

/// Why a path ends without its last statement.
enum Stop {
    Raised,
    Miss(Miss),
}

/// A call the walker has a rule for.
#[derive(Clone, Copy)]
enum Operation {
    Native(PythonIdentity),
    Intern,
}

/// One path through the function: the choices it replays and what it saw.
struct Path<'a> {
    tree: &'a Tree,
    module: &'a InitialNames,
    unicode: &'a UnicodeData,
    locals: &'a HashSet<&'a str>,
    names: HashMap<&'a str, Binding>,
    objects: Vec<ResultId>,
    choices: Vec<bool>,
    /// Choices replayed so far, then the points where this path chose first.
    taken: usize,
    opened: Vec<usize>,
    /// What the call may still produce. [`Path::spend`] is the one reader.
    budget: &'a mut usize,
    found: &'a mut EvaluatedTexts,
}

/// The texts `function` evaluates when it is called with `arguments`.
pub fn evaluated_texts(
    results: &mut Results,
    tree: &Tree,
    module: &InitialNames,
    function: NodeId,
    arguments: &TextArguments,
) -> EvaluatedTexts {
    let mut found = EvaluatedTexts::default();
    let Node::FunctionDef { args, body, .. } = tree.node(function) else {
        return found;
    };
    let unicode = tree.target.unicode();
    let locals = local_names(tree, *args, body);
    let mut pending = vec![Vec::new()];
    let mut paths = 0;
    let mut budget = MAX_STEPS;
    let gives_up = |found: &mut EvaluatedTexts, cause| {
        found.texts.clear();
        found.misses.insert(Miss {
            span: tree.source_key(function),
            cause,
        });
    };
    while let Some(choices) = pending.pop() {
        paths += 1;
        if paths > MAX_PATHS {
            gives_up(&mut found, MissCause::Paths);
            break;
        }
        let mut path = Path {
            tree,
            module,
            unicode,
            locals: &locals,
            names: HashMap::new(),
            objects: Vec::new(),
            choices,
            taken: 0,
            opened: Vec::new(),
            budget: &mut budget,
            found: &mut found,
        };
        let stop = path
            .parameters(results, *args, arguments)
            .and_then(|()| path.block(results, body));
        for &point in &path.opened {
            let mut other = path.choices[..point].to_vec();
            other.push(true);
            pending.push(other);
        }
        if budget == 0 {
            gives_up(&mut found, MissCause::Steps);
            break;
        }
        if let Err(Stop::Miss(miss)) = stop {
            found.misses.insert(miss);
        }
        if found.texts.len() > MAX_TEXTS {
            gives_up(&mut found, MissCause::Texts);
            break;
        }
    }
    found
}

/// Names the function binds. A nested scope can only add names, and a name
/// that is wrongly local is unknown.
fn local_names<'a>(tree: &'a Tree, args: NodeId, body: &[NodeId]) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    for id in std::iter::once(args)
        .chain(body.iter().copied())
        .flat_map(|root| tree.walk(root))
    {
        match tree.node(id) {
            Node::Arg { arg, .. } => {
                names.insert(&**arg);
            }
            Node::Name { id: name, ctx } if *ctx != crate::tree::Ctx::Load => {
                names.insert(&**name);
            }
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                names.insert(&**name);
            }
            Node::Alias { .. } => {
                names.insert(tree.import_binding(id));
            }
            Node::ExceptHandler {
                name: Some(name), ..
            } => {
                names.insert(&**name);
            }
            _ => {}
        }
    }
    names
}

fn integer(value: usize) -> Scalar {
    Scalar::Int(PyInt::Small(
        i64::try_from(value).expect("bounded sequence"),
    ))
}

impl<'a> Path<'a> {
    fn miss(&self, node: NodeId, cause: MissCause) -> Stop {
        Stop::Miss(Miss {
            span: self.tree.source_key(node),
            cause,
        })
    }

    /// Pay for `count` values. An empty budget stays empty and ends the call.
    fn spend(&mut self, count: usize) -> bool {
        let paid = count < *self.budget;
        *self.budget = if paid { *self.budget - count } else { 0 };
        paid
    }

    fn step(&mut self, node: NodeId) -> Result<(), Stop> {
        if self.spend(1) {
            Ok(())
        } else {
            Err(self.miss(node, MissCause::Steps))
        }
    }

    /// The elements of a sequence, each paid for. Every loop over the elements
    /// of a value reads them here.
    fn elements(&mut self, results: &mut Results, sequence: ResultId) -> Option<Vec<ResultId>> {
        let length = results.known_length(sequence)?;
        self.spend(length).then_some(())?;
        results.known_elements(sequence)
    }

    /// Pay for `bytes` bytes of text before they are made.
    fn spend_text(&mut self, bytes: usize) -> bool {
        self.spend(bytes.div_ceil(STEP_BYTES))
    }

    /// The next choice of this path. A new choice opens the other one.
    fn choose(&mut self) -> bool {
        if self.taken == self.choices.len() {
            self.opened.push(self.taken);
            self.choices.push(false);
        }
        self.taken += 1;
        self.choices[self.taken - 1]
    }

    fn parameters(
        &mut self,
        results: &mut Results,
        args: NodeId,
        arguments: &TextArguments,
    ) -> Result<(), Stop> {
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kw_defaults,
            kwarg,
            defaults,
        } = self.tree.node(args)
        else {
            unreachable!("a function has an arguments node");
        };
        let positional: Vec<NodeId> = posonlyargs.iter().chain(args).copied().collect();
        let mut keywords: BTreeMap<&str, ResultId> = arguments
            .keywords
            .iter()
            .map(|(name, value)| (&**name, *value))
            .collect();
        let first_default = positional.len() - defaults.len();
        for (index, &parameter) in positional.iter().enumerate() {
            let default = index
                .checked_sub(first_default)
                .map(|index| defaults[index]);
            let supplied = match arguments.positional.get(index) {
                Some(&value) => Some(value),
                None if index >= posonlyargs.len() => {
                    keywords.remove(self.parameter_name(parameter))
                }
                None => None,
            };
            self.parameter(results, parameter, supplied, default)?;
        }
        for (&parameter, &default) in kwonlyargs.iter().zip(kw_defaults) {
            let supplied = keywords.remove(self.parameter_name(parameter));
            self.parameter(results, parameter, supplied, default)?;
        }
        let extra = arguments
            .positional
            .get(positional.len()..)
            .unwrap_or_default();
        match vararg {
            Some(vararg) => {
                let value = results.sequence(Kind::Tuple, extra);
                self.bind(results, self.parameter_name(*vararg), value);
            }
            None if !extra.is_empty() => return Err(Stop::Raised),
            None => {}
        }
        match kwarg {
            Some(kwarg) => self.bind(results, self.parameter_name(*kwarg), results.unknown),
            None if !keywords.is_empty() => return Err(Stop::Raised),
            None => {}
        }
        Ok(())
    }

    fn parameter_name(&self, parameter: NodeId) -> &'a str {
        match self.tree.node(parameter) {
            Node::Arg { arg, .. } => arg,
            _ => unreachable!("a parameter is an arg node"),
        }
    }

    /// A call without a required argument raises before the body starts.
    fn parameter(
        &mut self,
        results: &mut Results,
        parameter: NodeId,
        supplied: Option<ResultId>,
        default: Option<NodeId>,
    ) -> Result<(), Stop> {
        let value = match (supplied, default) {
            (Some(value), _) => value,
            (None, Some(default)) => results.expression(self.tree, default, None),
            (None, None) => return Err(Stop::Raised),
        };
        self.bind(results, self.parameter_name(parameter), value);
        Ok(())
    }

    /// A list or dict is an object, so a later change is seen by each name.
    fn bind(&mut self, results: &Results, name: &'a str, value: ResultId) {
        let binding = if results.get(value).kind.is_mutable() {
            self.objects.push(value);
            Binding::Object(self.objects.len() - 1)
        } else {
            Binding::Value(value)
        };
        self.names.insert(name, binding);
    }

    fn block(&mut self, results: &mut Results, body: &'a [NodeId]) -> Result<Flow, Stop> {
        for &statement in body {
            match self.statement(results, statement)? {
                Flow::Next => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Next)
    }

    fn statement(&mut self, results: &mut Results, statement: NodeId) -> Result<Flow, Stop> {
        self.step(statement)?;
        match self.tree.node(statement) {
            Node::Expr { value } => {
                self.value(results, *value);
            }
            Node::Assign { targets, value, .. } => {
                let shared = self.object(*value);
                let result = self.value(results, *value);
                for &target in targets {
                    match (self.tree.node(target), shared) {
                        (Node::Name { id, .. }, Some(object)) => {
                            self.names.insert(id, Binding::Object(object));
                        }
                        _ => self.store(results, target, result),
                    }
                }
            }
            Node::AugAssign { target, op, value } => {
                let left = self.value(results, *target);
                let right = self.value(results, *value);
                let result = self.binary(results, left, *op, right);
                match self.object(*target) {
                    Some(object) => self.objects[object] = result,
                    None => self.store(results, *target, result),
                }
            }
            Node::AnnAssign { target, value, .. } => {
                if let Some(value) = value {
                    let value = self.value(results, *value);
                    self.store(results, *target, value);
                }
            }
            Node::If { test, body, orelse } => {
                let test = self.value(results, *test);
                let taken = match results.get(test).truth {
                    Some(truth) => truth,
                    // No text follows an arm that always raises.
                    None if self.always_raises(body) => false,
                    None if self.always_raises(orelse) => true,
                    None => self.choose(),
                };
                return self.block(results, if taken { body } else { orelse });
            }
            Node::For {
                target,
                iter,
                body,
                orelse,
                is_async: false,
            } => return self.for_loop(results, *target, *iter, body, orelse),
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => return self.try_statement(results, body, handlers, orelse, finalbody),
            Node::With {
                items,
                body,
                is_async: false,
            } => {
                for &item in items {
                    if let Node::WithItem {
                        context_expr,
                        optional_vars,
                    } = self.tree.node(item)
                    {
                        self.value(results, *context_expr);
                        if let Some(target) = optional_vars {
                            self.store(results, *target, results.unknown);
                        }
                    }
                }
                return self.block(results, body);
            }
            Node::Return { value } => {
                if let Some(value) = value {
                    self.value(results, *value);
                }
                return Ok(Flow::Return);
            }
            Node::Raise { .. } => return Err(Stop::Raised),
            Node::Assert { test, .. } => {
                let test = self.value(results, *test);
                if results.get(test).truth == Some(false) {
                    return Err(Stop::Raised);
                }
            }
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                self.bind(results, name, results.unknown);
            }
            Node::Import { names, .. } | Node::ImportFrom { names, .. } => {
                for &alias in names {
                    self.bind(results, self.tree.import_binding(alias), results.unknown);
                }
            }
            Node::Delete { targets } => {
                for &target in targets {
                    self.store(results, target, results.unknown);
                }
            }
            Node::Pass => {}
            Node::Break => return Ok(Flow::Break),
            Node::Continue => return Ok(Flow::Continue),
            _ => return Err(self.miss(statement, MissCause::Statement)),
        }
        Ok(Flow::Next)
    }

    fn always_raises(&self, body: &[NodeId]) -> bool {
        body.last()
            .is_some_and(|&last| matches!(self.tree.node(last), Node::Raise { .. }))
    }

    fn for_loop(
        &mut self,
        results: &mut Results,
        target: NodeId,
        iter: NodeId,
        body: &'a [NodeId],
        orelse: &'a [NodeId],
    ) -> Result<Flow, Stop> {
        let iterable = self.value(results, iter);
        let Some(elements) = self.elements(results, iterable) else {
            // Any iteration may have run: forget what the loop binds.
            for name in local_names(self.tree, target, body) {
                self.bind(results, name, results.unknown);
            }
            if self.choose() {
                match self.block(results, body)? {
                    Flow::Return => return Ok(Flow::Return),
                    Flow::Break => return Ok(Flow::Next),
                    Flow::Next | Flow::Continue => {}
                }
            }
            return self.block(results, orelse);
        };
        for element in elements {
            self.step(target)?;
            self.store(results, target, element);
            match self.block(results, body)? {
                Flow::Break => return Ok(Flow::Next),
                Flow::Return => return Ok(Flow::Return),
                Flow::Next | Flow::Continue => {}
            }
        }
        self.block(results, orelse)
    }

    /// An unknown operation may raise, so each handler is a path.
    fn try_statement(
        &mut self,
        results: &mut Results,
        body: &'a [NodeId],
        handlers: &'a [NodeId],
        orelse: &'a [NodeId],
        finalbody: &'a [NodeId],
    ) -> Result<Flow, Stop> {
        let handler = handlers.iter().find(|_| self.choose());
        let flow = match handler.map(|&handler| self.tree.node(handler)) {
            None => match self.block(results, body) {
                Ok(Flow::Next) => self.block(results, orelse),
                flow => flow,
            },
            Some(Node::ExceptHandler { name, body, .. }) => {
                if let Some(name) = name {
                    self.bind(results, name, results.unknown);
                }
                self.block(results, body)
            }
            Some(_) => unreachable!("a handler is an except node"),
        };
        match self.block(results, finalbody)? {
            Flow::Next => flow,
            last => Ok(last),
        }
    }

    /// The container a name holds.
    fn object(&self, node: NodeId) -> Option<usize> {
        let Node::Name { id, .. } = self.tree.node(node) else {
            return None;
        };
        match self.names.get(&**id) {
            Some(Binding::Object(object)) => Some(*object),
            _ => None,
        }
    }

    fn store(&mut self, results: &mut Results, target: NodeId, value: ResultId) {
        match self.tree.node(target) {
            Node::Name { id, .. } => self.bind(results, id, value),
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                let elements = self
                    .elements(results, value)
                    .filter(|elements| elements.len() == elts.len());
                for (index, &element) in elts.iter().enumerate() {
                    let value = elements
                        .as_ref()
                        .map_or(results.unknown, |elements| elements[index]);
                    self.store(results, element, value);
                }
            }
            Node::Starred { value: inner, .. } => self.store(results, *inner, results.unknown),
            Node::Subscript {
                value: owner,
                slice,
                ..
            } => {
                let index = self.value(results, *slice);
                let Some(object) = self.object(*owner) else {
                    return;
                };
                let list = self.objects[object];
                self.objects[object] = match self.elements(results, list) {
                    Some(_) => results.with_element(list, index, value),
                    None => results.unknown,
                };
            }
            Node::Attribute { value: owner, .. } => {
                if let Some(object) = self.object(*owner) {
                    self.objects[object] = results.unknown;
                }
            }
            _ => {}
        }
    }

    fn value(&mut self, results: &mut Results, node: NodeId) -> ResultId {
        match self.fact(results, node) {
            Some(value) => value,
            None => results.expression(self.tree, node, Some(self)),
        }
    }

    fn binary(
        &mut self,
        results: &mut Results,
        left: ResultId,
        operator: Operator,
        right: ResultId,
    ) -> ResultId {
        if operator == Operator::Add {
            let texts = results.text_bytes(left).zip(results.text_bytes(right));
            let lists = results.known_length(left).zip(results.known_length(right));
            let paid = match (texts, lists) {
                (Some((left, right)), _) => self.spend_text(left + right),
                (None, Some((left, right))) => self.spend(left + right),
                (None, None) => true,
            };
            if !paid {
                return results.unknown;
            }
            if let Some(joined) = results.concatenated(left, right) {
                return joined;
            }
        }
        results.binary(left, operator, right)
    }

    fn native(&self, results: &mut Results, identity: PythonIdentity) -> ResultId {
        let mut fields = results.fields();
        fields.identities = identity.mask();
        results.make(fields)
    }

    /// The native a value is, when it is exactly one.
    fn identity(&self, results: &Results, value: ResultId) -> Option<PythonIdentity> {
        let identities = results.get(value).identities;
        PythonIdentity::ALL
            .into_iter()
            .find(|identity| identity.mask() == identities)
            .filter(|identity| {
                !matches!(
                    identity,
                    PythonIdentity::OTHER | PythonIdentity::UNBOUND | PythonIdentity::INERT_VALUE
                )
            })
    }

    fn operation(&mut self, results: &mut Results, node: NodeId) -> Option<Operation> {
        if let Node::Attribute { value, attr, .. } = self.tree.node(node) {
            let owner = self.value(results, *value);
            return (&**attr == "intern"
                && self.identity(results, owner) == Some(PythonIdentity::SYS_MODULE))
            .then_some(Operation::Intern);
        }
        let value = self.value(results, node);
        self.identity(results, value).map(Operation::Native)
    }

    fn call(
        &mut self,
        results: &mut Results,
        call: NodeId,
        func: NodeId,
        args: &'a [NodeId],
        keywords: &'a [NodeId],
    ) -> ResultId {
        let values: Vec<ResultId> = args.iter().map(|&arg| self.value(results, arg)).collect();
        for &keyword in keywords {
            if let Node::Keyword { value, .. } = self.tree.node(keyword) {
                self.value(results, *value);
            }
        }
        let plain = keywords.is_empty()
            && !args
                .iter()
                .any(|&arg| matches!(self.tree.node(arg), Node::Starred { .. }));
        if let Node::Attribute { value, attr, .. } = self.tree.node(func)
            && plain
        {
            if let Some(object) = self.object(*value)
                && &**attr == "append"
                && let [element] = values[..]
            {
                let list = self.objects[object];
                self.objects[object] = match self.elements(results, list) {
                    Some(_) => results.appended(list, element),
                    None => results.unknown,
                };
                return results.scalar(Scalar::None, true);
            }
            let owner = self.value(results, *value);
            if let Some(method) = StringMethod::named(attr)
                && (method != StringMethod::Join
                    || values
                        .first()
                        .is_some_and(|&parts| self.elements(results, parts).is_some()))
                && let Some(result) =
                    results.string_method(self.unicode, owner, method, &values, &mut |bytes| {
                        self.spend_text(bytes)
                    })
            {
                return result;
            }
        }
        let operation = self.operation(results, func);
        if let Some(Operation::Native(identity)) = operation
            && let Some(mode) = text_mode(Some(identity))
        {
            self.site(results, call, mode, values.first().copied());
        } else if plain && let Some(operation) = operation {
            if let Some(result) = self.native_call(results, operation, args, &values) {
                return result;
            }
            if let Operation::Native(identity) = operation
                && reads_arguments_only(identity)
            {
                return results.unknown;
            }
        }
        self.escape(results, func, args, keywords);
        results.unknown
    }

    fn site(&mut self, results: &Results, call: NodeId, mode: TextMode, source: Option<ResultId>) {
        let text = source.and_then(|source| results.get(source).value.as_ref());
        match text.map(|text| &text.0) {
            Some(Scalar::Str(text)) => {
                self.found.texts.insert((call, mode, text.clone()));
            }
            _ => {
                self.found.misses.insert(Miss {
                    span: self.tree.source_key(call),
                    cause: MissCause::UnknownValue,
                });
            }
        }
    }

    /// An unknown callee may change each container it can reach.
    fn escape(
        &mut self,
        results: &Results,
        func: NodeId,
        args: &'a [NodeId],
        keywords: &'a [NodeId],
    ) {
        for id in std::iter::once(func)
            .chain(args.iter().chain(keywords).copied())
            .flat_map(|root| self.tree.walk(root))
        {
            if let Some(object) = self.object(id) {
                self.objects[object] = results.unknown;
            }
        }
    }

    fn native_call(
        &mut self,
        results: &mut Results,
        operation: Operation,
        args: &'a [NodeId],
        values: &[ResultId],
    ) -> Option<ResultId> {
        use PythonIdentity as Id;
        match (operation, values) {
            (Operation::Intern, [text]) => (results.get(*text).kind == Kind::Str).then_some(*text),
            (Operation::Native(Id::BUILTIN_STR), [value]) => {
                results.display_string(*value, &mut |bytes| self.spend_text(bytes))
            }
            (Operation::Native(Id::BUILTIN_LEN), [value]) => {
                let length = self.elements(results, *value)?.len();
                Some(results.scalar(integer(length), true))
            }
            (Operation::Native(Id::BUILTIN_LIST), [value]) => {
                let elements = self.elements(results, *value)?;
                Some(results.sequence(Kind::List, &elements))
            }
            (Operation::Native(Id::BUILTIN_TUPLE), [value]) => {
                let elements = self.elements(results, *value)?;
                Some(results.sequence(Kind::Tuple, &elements))
            }
            (Operation::Native(Id::BUILTIN_ENUMERATE), [value]) => {
                let elements = self.elements(results, *value)?;
                let pairs: Vec<ResultId> = elements
                    .into_iter()
                    .enumerate()
                    .map(|(index, element)| {
                        let index = results.scalar(integer(index), false);
                        results.sequence(Kind::Tuple, &[index, element])
                    })
                    .collect();
                Some(results.sequence(Kind::List, &pairs))
            }
            (Operation::Native(Id::BUILTIN_MAP), [_, iterable]) => {
                let function = self.operation(results, args[0])?;
                let elements = self.elements(results, *iterable)?;
                let mapped: Vec<ResultId> = elements
                    .into_iter()
                    .map(|element| {
                        self.native_call(results, function, &[], &[element])
                            .unwrap_or(results.unknown)
                    })
                    .collect();
                Some(results.sequence(Kind::List, &mapped))
            }
            (Operation::Native(Id::BUILTIN_TYPE), [value]) => {
                let class = exact_class(results.get(*value).kind)?;
                Some(self.native(results, class))
            }
            (Operation::Native(Id::BUILTIN_ISINSTANCE), [value, class]) => {
                let actual = exact_class(results.get(*value).kind)?;
                let class = self.identity(results, *class)?;
                exact_classes().find(|known| *known == class)?;
                let instance =
                    actual == class || actual == Id::BUILTIN_BOOL && class == Id::BUILTIN_INT;
                Some(results.scalar(Scalar::Bool(instance), true))
            }
            _ => None,
        }
    }

    /// Run a comprehension whose iterable is known, element by element.
    fn comprehension(
        &mut self,
        results: &mut Results,
        element: NodeId,
        generators: &[NodeId],
    ) -> Option<ResultId> {
        let [generator] = generators else {
            return None;
        };
        let Node::Comprehension {
            target,
            iter,
            ifs,
            is_async: false,
        } = self.tree.node(*generator)
        else {
            return None;
        };
        let iterable = self.value(results, *iter);
        let elements = self.elements(results, iterable)?;
        let outside = self.names.clone();
        let mut produced = Vec::with_capacity(elements.len());
        let mut known = true;
        'elements: for item in elements {
            self.store(results, *target, item);
            for &test in ifs {
                let test = self.value(results, test);
                match results.get(test).truth {
                    Some(true) => {}
                    Some(false) => continue 'elements,
                    None => known = false,
                }
            }
            produced.push(self.value(results, element));
        }
        self.names = outside;
        known.then(|| results.sequence(Kind::List, &produced))
    }
}

/// The class of a value whose exact kind is known.
fn exact_class(kind: Kind) -> Option<PythonIdentity> {
    Some(match kind {
        Kind::Str => PythonIdentity::BUILTIN_STR,
        Kind::Bytes => PythonIdentity::BUILTIN_BYTES,
        Kind::Int => PythonIdentity::BUILTIN_INT,
        Kind::Bool => PythonIdentity::BUILTIN_BOOL,
        Kind::Float => PythonIdentity::BUILTIN_FLOAT,
        Kind::List => PythonIdentity::BUILTIN_LIST,
        Kind::Tuple => PythonIdentity::BUILTIN_TUPLE,
        Kind::Dict => PythonIdentity::BUILTIN_DICT,
        _ => return None,
    })
}

fn exact_classes() -> impl Iterator<Item = PythonIdentity> {
    [
        Kind::Str,
        Kind::Bytes,
        Kind::Int,
        Kind::Bool,
        Kind::Float,
        Kind::List,
        Kind::Tuple,
        Kind::Dict,
    ]
    .into_iter()
    .filter_map(exact_class)
}

/// Natives that change no container they receive. HF-1445 owns the effects of
/// every native; this list ends when its table exists.
fn reads_arguments_only(identity: PythonIdentity) -> bool {
    matches!(
        identity,
        PythonIdentity::BUILTIN_STR
            | PythonIdentity::BUILTIN_LEN
            | PythonIdentity::BUILTIN_LIST
            | PythonIdentity::BUILTIN_TUPLE
            | PythonIdentity::BUILTIN_ENUMERATE
            | PythonIdentity::BUILTIN_MAP
            | PythonIdentity::BUILTIN_TYPE
            | PythonIdentity::BUILTIN_ISINSTANCE
            | PythonIdentity::BUILTIN_REVERSED
            | PythonIdentity::BUILTIN_ZIP
            | PythonIdentity::BUILTIN_DICT
            | PythonIdentity::BUILTIN_SET
            | PythonIdentity::BUILTIN_SORTED
    )
}

impl FactLookup for Path<'_> {
    /// Every expression, nested ones too, asks here first.
    fn fact(&mut self, results: &mut Results, node: NodeId) -> Option<ResultId> {
        if !self.spend(1) {
            return Some(results.unknown);
        }
        let tree = self.tree;
        match tree.node(node) {
            Node::Name { id, .. } => Some(match self.names.get(&**id) {
                Some(Binding::Value(value)) => *value,
                Some(Binding::Object(object)) => self.objects[*object],
                None if self.locals.contains(&**id) => results.unknown,
                None => match self.module.identity(id) {
                    Some(identity) => self.native(results, identity),
                    None => results.unknown,
                },
            }),
            Node::Call {
                func,
                args,
                keywords,
            } => Some(self.call(results, node, *func, args, keywords)),
            Node::BinOp { left, op, right } => {
                let left = self.value(results, *left);
                let right = self.value(results, *right);
                Some(self.binary(results, left, *op, right))
            }
            Node::NamedExpr { target, value } => {
                let value = self.value(results, *value);
                self.store(results, *target, value);
                Some(value)
            }
            Node::JoinedStr { values } => {
                let mut parts = Vec::with_capacity(values.len());
                for &part in values {
                    parts.push(match tree.node(part) {
                        Node::FormattedValue {
                            value,
                            conversion,
                            format_spec: None,
                        } => {
                            let value = self.value(results, *value);
                            results
                                .formatted(value, *conversion, &mut |bytes| self.spend_text(bytes))
                        }
                        Node::FormattedValue { .. } => None,
                        _ => Some(self.value(results, part)),
                    });
                }
                let parts: Option<Vec<ResultId>> = parts.into_iter().collect();
                Some(
                    parts
                        .and_then(|parts| {
                            results.joined_strings(&parts, &mut |bytes| self.spend_text(bytes))
                        })
                        .unwrap_or(results.unknown),
                )
            }
            Node::GeneratorExp { elt, generators } | Node::ListComp { elt, generators } => Some(
                self.comprehension(results, *elt, generators)
                    .unwrap_or(results.unknown),
            ),
            Node::SetComp { .. } | Node::DictComp { .. } | Node::Lambda { .. } => {
                Some(results.unknown)
            }
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let ([operator @ (CmpOp::Is | CmpOp::IsNot)], [right]) =
                    (&ops[..], &comparators[..])
                else {
                    return None;
                };
                let left = self.value(results, *left);
                let right = self.value(results, *right);
                let same = match (self.identity(results, left), self.identity(results, right)) {
                    (Some(left), Some(right)) => left == right,
                    _ => return Some(results.comparison(left, *operator, right)),
                };
                Some(results.scalar(Scalar::Bool(same == (*operator == CmpOp::Is)), false))
            }
            _ => None,
        }
    }
}
