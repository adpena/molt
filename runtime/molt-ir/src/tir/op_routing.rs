use super::names::{TirNameId, TirNameInterner};
use crate::call_binding::{KeywordNames, PythonSignature};
use crate::class_identity::ClassId;
use crate::ir::GlobalSlotRef;
use crate::native_callable_abi::NativeCallableAbi;
use crate::task_kind::TaskKind;

/// A class statement's typed identity and its program-slot spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassDefinition {
    id: ClassId,
    name: TirNameId,
}

impl ClassDefinition {
    pub fn intern(symbol: &str, names: &mut TirNameInterner) -> Self {
        Self {
            id: ClassId::of_definition(symbol),
            name: names.intern(symbol),
        }
    }

    pub(super) fn remap_name(&mut self, remap: &super::names::TirNameRemap) {
        self.name = remap.resolve(self.name);
    }

    pub fn name_id(&self) -> TirNameId {
        self.name
    }

    pub fn id(&self) -> ClassId {
        self.id
    }

    pub fn symbol<'a>(&self, names: &'a TirNameInterner) -> &'a str {
        names.resolve(self.name)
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

/// A method-cache record in one function. A method load and the call of
/// its complete pair use the same identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(transparent)]
pub struct MethodSiteId(u32);

impl MethodSiteId {
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }
}

impl std::fmt::Display for MethodSiteId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Routing fields decoded once from their SimpleIR transport.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpRouting<N = TirNameId, C = ClassDefinition> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_kind: Option<TaskKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_closure_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_type: Option<ContainerType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builtin_name: Option<N>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_symbol: Option<N>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_definition: Option<C>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_export: Option<N>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_binding: Option<NativeCallableBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_symbol: Option<N>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_callable_abi: Option<NativeCallableAbi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method_site: Option<MethodSiteId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_slot: Option<GlobalSlotRef<N>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python_signature: Option<Box<PythonSignature<N>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword_names: Option<Box<KeywordNames<N>>>,
}

impl OpRouting {
    /// A direct extension symbol and the machine ABI admitted at import.
    pub fn native_symbol_target(&self) -> Option<(TirNameId, NativeCallableAbi)> {
        Some((self.native_callable_symbol?, self.native_callable_abi?))
    }

    pub fn has_native_callable(&self) -> bool {
        self.native_callable_export.is_some()
            || self.native_callable_binding.is_some()
            || self.native_callable_symbol.is_some()
            || self.native_callable_abi.is_some()
    }

    pub(super) fn remap_names(&mut self, remap: &super::names::TirNameRemap) {
        for name in [
            &mut self.builtin_name,
            &mut self.runtime_symbol,
            &mut self.native_callable_export,
            &mut self.native_callable_symbol,
        ]
        .into_iter()
        .filter_map(Option::as_mut)
        {
            *name = remap.resolve(*name);
        }
        if let Some(slot) = &mut self.global_slot {
            slot.module = remap.resolve(slot.module);
        }
        if let Some(signature) = &mut self.python_signature {
            for name in signature
                .positional
                .iter_mut()
                .chain(&mut signature.keyword_only)
                .chain(&mut signature.keyword_only_defaults)
            {
                *name = remap.resolve(*name);
            }
        }
        if let Some(names) = &mut self.keyword_names {
            for name in &mut names.0 {
                *name = remap.resolve(*name);
            }
        }
        if let Some(class) = &mut self.class_definition {
            class.remap_name(remap);
        }
    }

    pub fn by_content<'a>(&self, names: &'a TirNameInterner) -> OpRouting<&'a str, &'a str> {
        self.map_names(|name| names.resolve(*name), |class| class.symbol(names))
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
                .map(|symbol| ClassDefinition::intern(symbol, names)),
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
            method_site: cold.method_site,
            python_signature: cold
                .python_signature
                .as_ref()
                .map(|signature| Box::new(signature.map_names(|text| names.intern(text)))),
            keyword_names: cold
                .keyword_names
                .as_ref()
                .map(|keywords| Box::new(keywords.map_names(|text| names.intern(text)))),
            global_slot: cold
                .global_slot
                .as_ref()
                .map(|slot| slot.map_module(|module| names.intern(module))),
        }
    }
}

impl<N, C> Default for OpRouting<N, C> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<N, C> OpRouting<N, C> {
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
        method_site: None,
        global_slot: None,
        python_signature: None,
        keyword_names: None,
    };

    pub(super) fn map_names<M, D>(
        &self,
        mut name: impl FnMut(&N) -> M,
        class: impl FnOnce(&C) -> D,
    ) -> OpRouting<M, D> {
        OpRouting {
            task_kind: self.task_kind,
            task_closure_size: self.task_closure_size,
            container_type: self.container_type,
            builtin_name: self.builtin_name.as_ref().map(&mut name),
            runtime_symbol: self.runtime_symbol.as_ref().map(&mut name),
            class_definition: self.class_definition.as_ref().map(class),
            native_callable_export: self.native_callable_export.as_ref().map(&mut name),
            native_callable_binding: self.native_callable_binding,
            native_callable_symbol: self.native_callable_symbol.as_ref().map(&mut name),
            native_callable_abi: self.native_callable_abi,
            method_site: self.method_site,
            global_slot: self
                .global_slot
                .as_ref()
                .map(|slot| slot.map_module(&mut name)),
            python_signature: self
                .python_signature
                .as_ref()
                .map(|signature| Box::new(signature.map_names(&mut name))),
            keyword_names: self
                .keyword_names
                .as_ref()
                .map(|keywords| Box::new(keywords.map_names(name))),
        }
    }
}
