//! Source keys: a node's location and CPython class name, shared by source
//! analysis and IR. One definition; `molt-discovery` builds keys from its
//! tree, and TIR readers key what they observe by them.

/// Source coordinates sort by CPython class spelling on the wire. Keep
/// this table sorted so the program compares only discriminants. Transfer
/// sites without an AST pattern are synthetic and never syntax refusals.
/// Each pattern names the discovery tree's `Node`, resolved where the
/// emitter expands it; this crate only reads the class names.
#[macro_export]
macro_rules! source_classes {
    ($emit:ident) => {
        $emit! {
            AnnAssign = "AnnAssign" => Statement Node::AnnAssign { .. },
            ArgumentReflectedGlobals = "Argument.reflected_globals",
            Assert = "Assert" => Statement Node::Assert { .. },
            Assign = "Assign" => Statement Node::Assign { .. },
            AsyncFor = "AsyncFor" => Statement Node::For { is_async: true, .. },
            AsyncFunctionDef = "AsyncFunctionDef" => Statement Node::FunctionDef { is_async: true, .. },
            AsyncWith = "AsyncWith" => Statement Node::With { is_async: true, .. },
            Attribute = "Attribute" => Expression Node::Attribute { .. },
            AugAssign = "AugAssign" => Statement Node::AugAssign { .. },
            Await = "Await" => Expression Node::Await { .. },
            BinOp = "BinOp" => Expression Node::BinOp { .. },
            BoolOp = "BoolOp" => Expression Node::BoolOp { .. },
            Break = "Break" => Statement Node::Break,
            Call = "Call" => Expression Node::Call { .. },
            CallAttribute = "Call.attribute",
            CallMappingValue = "Call.mapping_value",
            CallReflectedBuiltins = "Call.reflected_builtins",
            ClassDef = "ClassDef" => Statement Node::ClassDef { .. },
            Compare = "Compare" => Expression Node::Compare { .. },
            Constant = "Constant" => Expression Node::Constant { .. },
            Continue = "Continue" => Statement Node::Continue,
            DecoratorApply = "Decorator.apply",
            DecoratorClassMethod = "Decorator.class_method",
            DecoratorStaticMethod = "Decorator.static_method",
            Delete = "Delete" => Statement Node::Delete { .. },
            Dict = "Dict" => Expression Node::Dict { .. },
            DictComp = "DictComp" => Expression Node::DictComp { .. },
            ExceptHandler = "ExceptHandler" => Other Node::ExceptHandler { .. },
            Expr = "Expr" => Statement Node::Expr { .. },
            For = "For" => Statement Node::For { is_async: false, .. },
            FormattedValue = "FormattedValue" => Expression Node::FormattedValue { .. },
            FunctionDef = "FunctionDef" => Statement Node::FunctionDef { is_async: false, .. },
            GeneratorExp = "GeneratorExp" => Expression Node::GeneratorExp { .. },
            Global = "Global" => Statement Node::Global { .. },
            If = "If" => Statement Node::If { .. },
            IfExp = "IfExp" => Expression Node::IfExp { .. },
            Import = "Import" => Statement Node::Import { .. },
            ImportFrom = "ImportFrom" => Statement Node::ImportFrom { .. },
            Interpolation = "Interpolation" => Expression Node::Interpolation { .. },
            JoinedStr = "JoinedStr" => Expression Node::JoinedStr { .. },
            Lambda = "Lambda" => Expression Node::Lambda { .. },
            List = "List" => Expression Node::List { .. },
            ListComp = "ListComp" => Expression Node::ListComp { .. },
            MappingWrite = "Mapping.write",
            Match = "Match" => Statement Node::Match { .. },
            MatchAs = "MatchAs" => Other Node::MatchAs { .. },
            MatchClass = "MatchClass" => Other Node::MatchClass { .. },
            MatchMapping = "MatchMapping" => Other Node::MatchMapping { .. },
            MatchOr = "MatchOr" => Other Node::MatchOr { .. },
            MatchSequence = "MatchSequence" => Other Node::MatchSequence { .. },
            MatchSingleton = "MatchSingleton" => Other Node::MatchSingleton { .. },
            MatchStar = "MatchStar" => Other Node::MatchStar { .. },
            MatchValue = "MatchValue" => Other Node::MatchValue { .. },
            Module = "Module" => Other Node::Module { .. },
            Name = "Name" => Expression Node::Name { .. },
            NamedExpr = "NamedExpr" => Expression Node::NamedExpr { .. },
            Nonlocal = "Nonlocal" => Statement Node::Nonlocal { .. },
            ParamSpec = "ParamSpec" => Other Node::ParamSpec { .. },
            Pass = "Pass" => Statement Node::Pass,
            Raise = "Raise" => Statement Node::Raise { .. },
            Return = "Return" => Statement Node::Return { .. },
            Set = "Set" => Expression Node::Set { .. },
            SetComp = "SetComp" => Expression Node::SetComp { .. },
            Slice = "Slice" => Expression Node::Slice { .. },
            Starred = "Starred" => Expression Node::Starred { .. },
            Subscript = "Subscript" => Expression Node::Subscript { .. },
            TemplateStr = "TemplateStr" => Expression Node::TemplateStr { .. },
            Try = "Try" => Statement Node::Try { is_star: false, .. },
            TryStar = "TryStar" => Statement Node::Try { is_star: true, .. },
            Tuple = "Tuple" => Expression Node::Tuple { .. },
            TypeAlias = "TypeAlias" => Statement Node::TypeAlias { .. },
            TypeVar = "TypeVar" => Other Node::TypeVar { .. },
            TypeVarTuple = "TypeVarTuple" => Other Node::TypeVarTuple { .. },
            UnaryOp = "UnaryOp" => Expression Node::UnaryOp { .. },
            While = "While" => Statement Node::While { .. },
            With = "With" => Statement Node::With { is_async: false, .. },
            Yield = "Yield" => Expression Node::Yield { .. },
            YieldFrom = "YieldFrom" => Expression Node::YieldFrom { .. },
            YieldFromElements = "YieldFrom.elements",
            Alias = "alias" => Other Node::Alias { .. },
            Arg = "arg" => Other Node::Arg { .. },
            Arguments = "arguments" => Other Node::Arguments { .. },
            Comprehension = "comprehension" => Other Node::Comprehension { .. },
            Keyword = "keyword" => Other Node::Keyword { .. },
            MatchCase = "match_case" => Other Node::MatchCase { .. },
            Withitem = "withitem" => Other Node::WithItem { .. },
        }
    };
}

macro_rules! source_kind_enum {
    ($($class:ident = $name:literal $(=> $family:ident $pattern:pat)?,)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum SourceKind { $($class,)+ }

        impl SourceKind {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$class => $name,)+ }
            }
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$class),)+
                    _ => None,
                }
            }
        }
    };
}

source_classes!(source_kind_enum);

impl std::fmt::Display for SourceKind {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.as_str())
    }
}

/// `PythonSourceKey`: a node's location and class name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub kind: SourceKind,
}

impl SourceKey {
    /// Keep the lexical source-class spelling at the wire boundary.
    pub const fn coordinates(self) -> (u32, u32, u32, u32, &'static str) {
        (
            self.line,
            self.col,
            self.end_line,
            self.end_col,
            self.kind.as_str(),
        )
    }
}
