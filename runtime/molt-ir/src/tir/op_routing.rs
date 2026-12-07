use super::names::{TirNameId, TirNameInterner};
use crate::class_identity::ClassId;
use crate::native_callable_abi::NativeCallableAbi;
use crate::task_kind::TaskKind;

/// A class statement's typed identity and its program-slot spelling.
/// Deserialization recreates the identity from the same spelling as lift.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(from = "TirNameId", into = "TirNameId")]
pub struct ClassDefinition {
    id: ClassId,
    name: TirNameId,
}

impl ClassDefinition {
    pub fn id(&self) -> ClassId {
        self.id
    }

    pub fn symbol(&self) -> &str {
        self.name.as_str()
    }
}

impl From<TirNameId> for ClassDefinition {
    fn from(name: TirNameId) -> Self {
        let id = ClassId::of_definition(name.as_str());
        Self { id, name }
    }
}

impl From<&str> for ClassDefinition {
    fn from(symbol: &str) -> Self {
        Self::from(TirNameId::from(symbol))
    }
}

impl From<ClassDefinition> for TirNameId {
    fn from(definition: ClassDefinition) -> Self {
        definition.name
    }
}

/// How the source extension supplies a native callable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeCallableBinding {
    ModuleAttr,
    DirectSymbol,
}

impl NativeCallableBinding {
    pub fn from_token(token: &str) -> Option<Self> {
        match token {
            "module_attr" => Some(Self::ModuleAttr),
            "direct_symbol" => Some(Self::DirectSymbol),
            _ => None,
        }
    }

    pub const fn token(self) -> &'static str {
        match self {
            Self::ModuleAttr => "module_attr",
            Self::DirectSymbol => "direct_symbol",
        }
    }
}

/// Container routing facts admitted by SimpleIR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum ContainerType {
    ByteArray,
    Bytes,
    Dict,
    FrozenSet,
    List,
    ListBool,
    ListFloat,
    Range,
    Set,
    Str,
    Tuple,
}

impl ContainerType {
    const ALL: [Self; 11] = [
        Self::ByteArray,
        Self::Bytes,
        Self::Dict,
        Self::FrozenSet,
        Self::List,
        Self::ListBool,
        Self::ListFloat,
        Self::Range,
        Self::Set,
        Self::Str,
        Self::Tuple,
    ];

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.token() == token)
    }

    pub const fn token(self) -> &'static str {
        match self {
            Self::ByteArray => "bytearray",
            Self::Bytes => "bytes",
            Self::Dict => "dict",
            Self::FrozenSet => "frozenset",
            Self::List => "list",
            Self::ListBool => "list_bool",
            Self::ListFloat => "list_float",
            Self::Range => "range",
            Self::Set => "set",
            Self::Str => "str",
            Self::Tuple => "tuple",
        }
    }
}

/// Routing fields decoded once from their SimpleIR transport.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpRouting {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_kind: Option<TaskKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_closure_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_type: Option<ContainerType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builtin_name: Option<TirNameId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_symbol: Option<TirNameId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_definition: Option<ClassDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_export: Option<TirNameId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_binding: Option<NativeCallableBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_symbol: Option<TirNameId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_abi: Option<NativeCallableAbi>,
}

impl OpRouting {
    pub const EMPTY: Self = Self {
        task_kind: None,
        task_closure_size: None,
        container_type: None,
        builtin_name: None,
        runtime_symbol: None,
        class_definition: None,
        native_callable_export: None,
        native_callable_binding: None,
        native_callable_symbol: None,
        native_callable_abi: None,
    };

    pub fn has_native_callable(&self) -> bool {
        self.native_callable_export.is_some()
            || self.native_callable_binding.is_some()
            || self.native_callable_symbol.is_some()
            || self.native_callable_abi.is_some()
    }

    pub(super) fn reintern(&mut self, names: &mut TirNameInterner) {
        for name in [
            &mut self.builtin_name,
            &mut self.runtime_symbol,
            &mut self.native_callable_export,
            &mut self.native_callable_symbol,
        ]
        .into_iter()
        .filter_map(Option::as_mut)
        {
            *name = names.intern(name.as_str());
        }
        if let Some(class) = &mut self.class_definition {
            class.name = names.intern(class.name.as_str());
        }
    }

    pub(super) fn lift(op: &crate::OpIR, names: &mut TirNameInterner) -> Self {
        let cold = op.cold();
        Self {
            task_kind: cold
                .task_kind
                .as_deref()
                .map(|name| TaskKind::parse(name).expect("SimpleIR admits task constructor kind")),
            task_closure_size: cold.task_closure_size,
            container_type: cold.container_type.as_deref().map(|name| {
                ContainerType::from_token(name).expect("SimpleIR admits container type")
            }),
            builtin_name: cold.builtin_name.as_deref().map(|name| names.intern(name)),
            runtime_symbol: cold
                .runtime_symbol
                .as_deref()
                .map(|name| names.intern(name)),
            class_definition: cold
                .class_definition
                .as_deref()
                .map(|symbol| ClassDefinition::from(names.intern(symbol))),
            native_callable_export: cold
                .native_callable_export
                .as_deref()
                .map(|name| names.intern(name)),
            native_callable_binding: cold.native_callable_binding.as_deref().map(|binding| {
                NativeCallableBinding::from_token(binding)
                    .expect("SimpleIR admits callable binding")
            }),
            native_callable_symbol: cold
                .native_callable_symbol
                .as_deref()
                .map(|symbol| names.intern(symbol)),
            native_callable_abi: cold.native_callable_abi.as_deref().map(|abi| {
                crate::native_callable_abi::parse_native_callable_abi(abi)
                    .expect("SimpleIR admits callable ABI")
            }),
        }
    }
}
