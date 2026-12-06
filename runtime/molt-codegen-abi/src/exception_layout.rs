//! Canonical typed builtin-exception payload layouts.
//!
//! CPython's builtin exceptions share the `BaseException` prefix, but nine
//! layout families append typed state.  Runtime payload allocation, attribute
//! semantics, and the CPython ABI projection all consume this table so the
//! field order and class-to-layout mapping cannot drift independently.

/// Word slots of the common exception payload prefix, from the object
/// address. Typed builtin state starts at [`EXCEPTION_TYPED_TAIL_SLOT`] and is
/// sized by [`ExceptionLayoutKind::tail_policies`]. The runtime allocates,
/// reads and writes by these slots; compiled code loads by them.
pub const EXCEPTION_MSG_SLOT: usize = 0;
pub const EXCEPTION_CAUSE_SLOT: usize = 1;
pub const EXCEPTION_CONTEXT_SLOT: usize = 2;
pub const EXCEPTION_SUPPRESS_SLOT: usize = 3;
pub const EXCEPTION_TRACE_SLOT: usize = 4;
pub const EXCEPTION_ARGS_SLOT: usize = 5;
pub const EXCEPTION_DICT_SLOT: usize = 6;
pub const EXCEPTION_ARGS_PAYLOAD_SLOT: usize = 7;
pub const EXCEPTION_NOTES_SLOT: usize = 8;
/// An immutable, non-reference word holding the `ExceptionLayoutKind` tag.
pub const EXCEPTION_LAYOUT_KIND_SLOT: usize = 9;
pub const EXCEPTION_TYPED_TAIL_SLOT: usize = 10;
pub const EXCEPTION_FIXED_WORDS: usize = EXCEPTION_TYPED_TAIL_SLOT;
/// An absent object member: the pending word, not None (`del` writes it back).
pub const EXCEPTION_FIELD_MISSING_BITS: u64 = crate::QNAN | crate::TAG_PENDING;
/// An absent `Py_ssize_t` member.
pub const EXCEPTION_PY_SSIZE_MISSING: u64 = (-1isize) as u64;

/// The word slot that holds `field` in an exception of `layout`: the message
/// slot for a message alias, else its position in the typed tail. None when
/// the layout has no such member.
pub const fn exception_field_slot(
    layout: ExceptionLayoutKind,
    field: ExceptionTypedField,
) -> Option<usize> {
    let policies = layout.field_policies();
    let mut tail = 0;
    let mut index = 0;
    while index < policies.len() {
        let policy = &policies[index];
        let message = policy.storage as u8 == ExceptionFieldStorage::RuntimeMessage as u8;
        if policy.field as u8 == field as u8 {
            return Some(if message {
                EXCEPTION_MSG_SLOT
            } else {
                EXCEPTION_TYPED_TAIL_SLOT + tail
            });
        }
        if !message {
            tail += 1;
        }
        index += 1;
    }
    None
}

pub const MAX_EXCEPTION_TYPED_FIELDS: usize = max_exception_typed_fields();
pub const MAX_EXCEPTION_TYPED_TAIL_WORDS: usize = max_exception_typed_tail_words();

/// Positional constructor forms for the concrete Unicode error roots.
/// Argument positions are shared by materialization and field projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnicodeErrorConstructor {
    Encode,
    Decode,
    Translate,
}

pub struct UnicodeErrorArguments<T> {
    pub encoding: Option<T>,
    pub object: T,
    pub start: T,
    pub end: T,
    pub reason: T,
}

impl UnicodeErrorConstructor {
    pub const fn for_root(root: ExceptionLayoutRoot) -> Option<Self> {
        match root {
            ExceptionLayoutRoot::UnicodeEncodeError => Some(Self::Encode),
            ExceptionLayoutRoot::UnicodeDecodeError => Some(Self::Decode),
            ExceptionLayoutRoot::UnicodeTranslateError => Some(Self::Translate),
            _ => None,
        }
    }

    pub const fn positional_count(self) -> usize {
        match self {
            Self::Encode | Self::Decode => 5,
            Self::Translate => 4,
        }
    }

    pub const fn object_index(self) -> usize {
        self.positional_count() - 4
    }

    /// Returns None for a wrong number of arguments. Value validation stays
    /// in constructor order: encoding, object, positions, reason, buffer.
    pub fn arguments<T: Copy>(self, args: &[T]) -> Option<UnicodeErrorArguments<T>> {
        if args.len() != self.positional_count() {
            return None;
        }
        let object = self.object_index();
        Some(UnicodeErrorArguments {
            encoding: (object != 0).then(|| args[0]),
            object: args[object],
            start: args[object + 1],
            end: args[object + 2],
            reason: args[object + 3],
        })
    }
}

/// Arguments that initialize OSError's typed fields. Other arities keep
/// the fields at their defaults and retain the original args unchanged.
pub struct OSErrorArguments<T> {
    pub errno: T,
    pub strerror: T,
    pub third: Option<T>,
    pub winerror: Option<T>,
    pub filename2: Option<T>,
}

pub enum OSErrorThird<T> {
    CharactersWritten(T),
    Filename(T),
}

impl<T: Copy> OSErrorArguments<T> {
    pub fn from_positional(args: &[T]) -> Option<Self> {
        if !(2..=5).contains(&args.len()) {
            return None;
        }
        Some(Self {
            errno: args[0],
            strerror: args[1],
            third: args.get(2).copied(),
            winerror: args.get(3).copied(),
            filename2: args.get(4).copied(),
        })
    }

    /// A three-argument exact BlockingIOError puts an integral third argument
    /// in characters_written. Every other non-None third argument is a filename.
    pub fn third_field(
        &self,
        exact_blocking: bool,
        is_integral: impl FnOnce(T) -> bool,
        is_none: impl FnOnce(T) -> bool,
    ) -> Option<OSErrorThird<T>> {
        let third = self.third?;
        if exact_blocking && self.winerror.is_none() && is_integral(third) {
            Some(OSErrorThird::CharactersWritten(third))
        } else if !is_none(third) {
            Some(OSErrorThird::Filename(third))
        } else {
            None
        }
    }
}

/// Physical payload family after the common `BaseException` fields.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ExceptionLayoutKind {
    #[default]
    Base = 0,
    Group = 1,
    Syntax = 2,
    Import = 3,
    Unicode = 4,
    SystemExit = 5,
    OSError = 6,
    StopIteration = 7,
    NameError = 8,
    AttributeError = 9,
}

/// Canonical physical root identity. Kinds describe byte shape; roots also
/// distinguish same-shaped but layout-incompatible CPython bases (notably the
/// three concrete Unicode error families) for multiple-inheritance checks.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ExceptionLayoutRoot {
    #[default]
    Base = 0,
    BaseExceptionGroup = 1,
    SyntaxError = 2,
    ImportError = 3,
    UnicodeDecodeError = 4,
    UnicodeEncodeError = 5,
    UnicodeTranslateError = 6,
    SystemExit = 7,
    OSError = 8,
    StopIteration = 9,
    NameError = 10,
    AttributeError = 11,
}

impl ExceptionLayoutRoot {
    pub const ALL: [Self; 12] = [
        Self::Base,
        Self::BaseExceptionGroup,
        Self::SyntaxError,
        Self::ImportError,
        Self::UnicodeDecodeError,
        Self::UnicodeEncodeError,
        Self::UnicodeTranslateError,
        Self::SystemExit,
        Self::OSError,
        Self::StopIteration,
        Self::NameError,
        Self::AttributeError,
    ];

    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Base),
            1 => Some(Self::BaseExceptionGroup),
            2 => Some(Self::SyntaxError),
            3 => Some(Self::ImportError),
            4 => Some(Self::UnicodeDecodeError),
            5 => Some(Self::UnicodeEncodeError),
            6 => Some(Self::UnicodeTranslateError),
            7 => Some(Self::SystemExit),
            8 => Some(Self::OSError),
            9 => Some(Self::StopIteration),
            10 => Some(Self::NameError),
            11 => Some(Self::AttributeError),
            _ => None,
        }
    }

    pub const fn kind(self) -> ExceptionLayoutKind {
        match self {
            Self::Base => ExceptionLayoutKind::Base,
            Self::BaseExceptionGroup => ExceptionLayoutKind::Group,
            Self::SyntaxError => ExceptionLayoutKind::Syntax,
            Self::ImportError => ExceptionLayoutKind::Import,
            Self::UnicodeDecodeError | Self::UnicodeEncodeError | Self::UnicodeTranslateError => {
                ExceptionLayoutKind::Unicode
            }
            Self::SystemExit => ExceptionLayoutKind::SystemExit,
            Self::OSError => ExceptionLayoutKind::OSError,
            Self::StopIteration => ExceptionLayoutKind::StopIteration,
            Self::NameError => ExceptionLayoutKind::NameError,
            Self::AttributeError => ExceptionLayoutKind::AttributeError,
        }
    }

    /// The builtin class that introduces this layout.
    pub const fn owner_kind(self) -> BuiltinExc {
        match self {
            Self::Base => BuiltinExc::BaseException,
            Self::BaseExceptionGroup => BuiltinExc::BaseExceptionGroup,
            Self::SyntaxError => BuiltinExc::SyntaxError,
            Self::ImportError => BuiltinExc::ImportError,
            Self::UnicodeDecodeError => BuiltinExc::UnicodeDecodeError,
            Self::UnicodeEncodeError => BuiltinExc::UnicodeEncodeError,
            Self::UnicodeTranslateError => BuiltinExc::UnicodeTranslateError,
            Self::SystemExit => BuiltinExc::SystemExit,
            Self::OSError => BuiltinExc::OSError,
            Self::StopIteration => BuiltinExc::StopIteration,
            Self::NameError => BuiltinExc::NameError,
            Self::AttributeError => BuiltinExc::AttributeError,
        }
    }
}

impl ExceptionLayoutKind {
    pub const ALL: [Self; 10] = [
        Self::Base,
        Self::Group,
        Self::Syntax,
        Self::Import,
        Self::Unicode,
        Self::SystemExit,
        Self::OSError,
        Self::StopIteration,
        Self::NameError,
        Self::AttributeError,
    ];

    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Base),
            1 => Some(Self::Group),
            2 => Some(Self::Syntax),
            3 => Some(Self::Import),
            4 => Some(Self::Unicode),
            5 => Some(Self::SystemExit),
            6 => Some(Self::OSError),
            7 => Some(Self::StopIteration),
            8 => Some(Self::NameError),
            9 => Some(Self::AttributeError),
            _ => None,
        }
    }

    pub const fn tail_word_count(self) -> usize {
        let policies = self.field_policies();
        let mut count = 0;
        let mut index = 0;
        while index < policies.len() {
            if policies[index].storage as u8 != ExceptionFieldStorage::RuntimeMessage as u8 {
                count += 1;
            }
            index += 1;
        }
        count
    }

    pub const fn field_policies(self) -> &'static [ExceptionFieldPolicy] {
        exception_kinds_generated::layout_field_policies(self)
    }

    pub const fn field_policy(
        self,
        field: ExceptionTypedField,
    ) -> Option<&'static ExceptionFieldPolicy> {
        let policies = self.field_policies();
        let mut index = 0;
        while index < policies.len() {
            if policies[index].field as u8 == field as u8 {
                return Some(&policies[index]);
            }
            index += 1;
        }
        None
    }

    /// Ordered physical runtime-tail policies. Message aliases are the only
    /// fields stored in the common prefix and are declared first in their
    /// layout rows, so this is a zero-allocation view of the canonical table.
    pub fn tail_policies(self) -> &'static [ExceptionFieldPolicy] {
        let policies = self.field_policies();
        let mut first = 0;
        while first < policies.len()
            && policies[first].storage == ExceptionFieldStorage::RuntimeMessage
        {
            first += 1;
        }
        &policies[first..]
    }

    /// The CPython class whose constructor declares this layout's keyword
    /// fields. Its name labels an unexpected keyword; a layout with no keyword
    /// field has no owner, and CPython refuses every keyword by type name.
    pub const fn constructor_keyword_owner(self) -> Option<&'static str> {
        match self {
            Self::Import => Some("ImportError"),
            Self::NameError => Some("NameError"),
            Self::AttributeError => Some("AttributeError"),
            Self::Base
            | Self::Group
            | Self::Syntax
            | Self::Unicode
            | Self::SystemExit
            | Self::OSError
            | Self::StopIteration => None,
        }
    }

    pub fn constructor_keyword_policies(
        self,
    ) -> impl Clone + Iterator<Item = &'static ExceptionFieldPolicy> {
        self.field_policies()
            .iter()
            .filter(|policy| policy.constructor_keyword)
    }

    pub fn constructor_keyword_policy(
        self,
        python_name: &str,
    ) -> Option<&'static ExceptionFieldPolicy> {
        self.constructor_keyword_policies()
            .find(|policy| policy.python_name == python_name)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionFieldStorage {
    /// Stores the original message object in the common runtime word; no
    /// typed-tail word and no formatted-text cache. Absence differs from None.
    RuntimeMessage = 0,
    Object = 1,
    PySsize = 2,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionMissingRead {
    None = 0,
    AttributeError = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExceptionFieldPolicy {
    pub field: ExceptionTypedField,
    pub python_name: &'static str,
    pub storage: ExceptionFieldStorage,
    pub writable: bool,
    pub deletable: bool,
    /// Accepted by the declaring builtin's constructor as a keyword.
    pub constructor_keyword: bool,
    pub missing_read: ExceptionMissingRead,
}

/// Python-visible field identity shared by runtime and native C declarations.
/// Reserved physical notes metadata deliberately has no attribute declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionAttributeField {
    Dictionary,
    Args,
    Traceback,
    Context,
    Cause,
    SuppressContext,
    Typed(ExceptionTypedField),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionDescriptorKind {
    Member,
    GetSet,
}

impl ExceptionAttributeField {
    pub const fn operation(self) -> u32 {
        match self {
            Self::Dictionary => 1,
            Self::Args => 2,
            Self::Traceback => 3,
            Self::Context => 4,
            Self::Cause => 5,
            Self::SuppressContext => 6,
            Self::Typed(field) => 256 + field as u32,
        }
    }

    pub fn from_operation(operation: u32) -> Option<Self> {
        Some(match operation {
            1 => Self::Dictionary,
            2 => Self::Args,
            3 => Self::Traceback,
            4 => Self::Context,
            5 => Self::Cause,
            6 => Self::SuppressContext,
            operation => Self::Typed(ExceptionTypedField::from_u8(
                u8::try_from(operation.checked_sub(256)?).ok()?,
            )?),
        })
    }

    pub const fn descriptor_kind(self) -> ExceptionDescriptorKind {
        match self {
            Self::SuppressContext => ExceptionDescriptorKind::Member,
            Self::Typed(ExceptionTypedField::OSErrorCharactersWritten) => {
                ExceptionDescriptorKind::GetSet
            }
            Self::Typed(_) => ExceptionDescriptorKind::Member,
            _ => ExceptionDescriptorKind::GetSet,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExceptionAttributeDeclaration {
    pub field: ExceptionAttributeField,
    pub python_name: &'static str,
}

const BASE_ATTRIBUTE_DECLARATIONS: &[ExceptionAttributeDeclaration] = &[
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::Dictionary,
        python_name: "__dict__",
    },
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::Args,
        python_name: "args",
    },
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::Traceback,
        python_name: "__traceback__",
    },
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::Context,
        python_name: "__context__",
    },
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::Cause,
        python_name: "__cause__",
    },
    ExceptionAttributeDeclaration {
        field: ExceptionAttributeField::SuppressContext,
        python_name: "__suppress_context__",
    },
];

impl ExceptionLayoutRoot {
    /// Only the declaring root publishes these entries. Descendants inherit
    /// through their real MRO; Python names do not select physical accessors.
    pub fn attribute_declarations(self) -> impl Iterator<Item = ExceptionAttributeDeclaration> {
        BASE_ATTRIBUTE_DECLARATIONS
            .iter()
            .copied()
            .filter(move |_| self == Self::Base)
            .chain(self.kind().field_policies().iter().map(|policy| {
                ExceptionAttributeDeclaration {
                    field: ExceptionAttributeField::Typed(policy.field),
                    python_name: policy.python_name,
                }
            }))
    }
}

const fn max_exception_typed_fields() -> usize {
    let mut max = 0;
    let mut index = 0;
    while index < ExceptionLayoutKind::ALL.len() {
        let kind = ExceptionLayoutKind::ALL[index];
        let len = kind.field_policies().len();
        if len > max {
            max = len;
        }
        index += 1;
    }
    max
}

const fn max_exception_typed_tail_words() -> usize {
    let mut max = 0;
    let mut index = 0;
    while index < ExceptionLayoutKind::ALL.len() {
        let kind = ExceptionLayoutKind::ALL[index];
        let len = kind.tail_word_count();
        if len > max {
            max = len;
        }
        index += 1;
    }
    max
}

/// Canonical builtin-exception inheritance shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionBaseSpec {
    Root,
    One(BuiltinExc),
    Two(BuiltinExc, BuiltinExc),
}

/// Declaring builtin string-slot identity, independent of physical layout.
/// KeyError shares BaseException's layout but owns a different __str__ slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionStrSlot {
    Base,
    Group,
    KeyError,
    Syntax,
    Import,
    OSError,
    UnicodeDecode,
    UnicodeEncode,
    UnicodeTranslate,
}

/// Canonical rows own inheritance and physical layout. Compatibility aliases
/// own only their public name and canonical identity, so alias rows cannot
/// silently fork the canonical class's hierarchy or storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BuiltinExceptionDefinition {
    Canonical {
        kind: BuiltinExc,
        bases: ExceptionBaseSpec,
        introduced_layout_root: Option<ExceptionLayoutRoot>,
    },
    Alias {
        canonical: BuiltinExc,
    },
}

/// One row is the authority for builtin identity, compatibility aliases,
/// inheritance, and physical layout. Runtime class bootstrap and the CPython
/// ABI consume the resolved row instead of maintaining parallel name switches.
/// `runtime/exception_kinds.toml` generates the rows
/// (`exception_kinds_generated.rs`); `BuiltinExc` indexes them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuiltinExceptionSpec {
    name: &'static str,
    definition: BuiltinExceptionDefinition,
    minimum_python_minor: u32,
    /// `(spelling, minor)`: the class's `__name__` before CPython renamed it in
    /// that minor (3.13 renamed `signal.itimer_error` to `ItimerError`).
    former_name: Option<(&'static str, u32)>,
    windows_only: bool,
    builtin_binding: bool,
    name_lookup: bool,
    declared_str_slot: Option<ExceptionStrSlot>,
    declares_repr: bool,
    heap_type: bool,
    module: &'static str,
}

pub(crate) const fn exception_spec(
    name: &'static str,
    kind: BuiltinExc,
    bases: ExceptionBaseSpec,
    introduced_layout_root: Option<ExceptionLayoutRoot>,
) -> BuiltinExceptionSpec {
    BuiltinExceptionSpec {
        name,
        definition: BuiltinExceptionDefinition::Canonical {
            kind,
            bases,
            introduced_layout_root,
        },
        minimum_python_minor: 12,
        former_name: None,
        windows_only: false,
        builtin_binding: true,
        name_lookup: true,
        declared_str_slot: None,
        declares_repr: false,
        heap_type: false,
        module: "builtins",
    }
}

pub(crate) const fn exception_alias(
    name: &'static str,
    canonical: BuiltinExc,
) -> BuiltinExceptionSpec {
    BuiltinExceptionSpec {
        name,
        definition: BuiltinExceptionDefinition::Alias { canonical },
        minimum_python_minor: 12,
        former_name: None,
        windows_only: false,
        builtin_binding: true,
        name_lookup: true,
        declared_str_slot: None,
        declares_repr: false,
        heap_type: false,
        module: "builtins",
    }
}

/// Resolve a builtin spelling at a string boundary (the CPython ABI and the
/// string `exception_new` op kind). Runtime raises use `BuiltinExc` directly.
pub fn builtin_exception_spec(name: &str) -> Option<&'static BuiltinExceptionSpec> {
    match BuiltinExc::from_name(name) {
        Some(kind) => Some(kind.spec()),
        None => builtin_exception_alias(name),
    }
}

/// Runtime exception identities and their target-gated Python namespace projections.
pub fn builtin_exception_specs() -> &'static [BuiltinExceptionSpec] {
    &BUILTIN_EXCEPTION_SPECS
}

impl BuiltinExceptionSpec {
    pub(crate) const fn with_heap_class(mut self, module: &'static str) -> Self {
        self.heap_type = true;
        self.module = module;
        self
    }

    pub(crate) const fn without_builtin_binding(mut self) -> Self {
        self.builtin_binding = false;
        self
    }

    /// Origin and publication belong to the canonical row, never its name.
    pub fn is_heap_type(&'static self) -> bool {
        self.canonical().heap_type
    }

    pub fn module(&'static self) -> &'static str {
        self.canonical().module
    }

    pub(crate) const fn with_str_slot(mut self, slot: ExceptionStrSlot) -> Self {
        self.declared_str_slot = Some(slot);
        self
    }

    pub(crate) const fn with_repr(mut self) -> Self {
        self.declares_repr = true;
        self
    }

    /// The row's `__name__` is not a builtins spelling (`binascii.Error`), so
    /// string-boundary lookup never resolves it; only its `BuiltinExc` does.
    pub(crate) const fn without_name_lookup(mut self) -> Self {
        self.name_lookup = false;
        self
    }

    /// Only declarations belong in a builtin's own dictionary. Other rows
    /// inherit through their ordinary bases, including explicit slot calls.
    pub fn declared_str_slot(&'static self) -> Option<ExceptionStrSlot> {
        self.canonical().declared_str_slot
    }

    pub fn declares_repr(&'static self) -> bool {
        self.canonical().declares_repr
    }

    /// Effective immutable builtin slots, including inherited declarations.
    /// Cold exception reporting needs these before runtime dictionaries exist;
    /// dictionary publication still uses only the declarations above.
    pub fn effective_render_slots(&'static self) -> (ExceptionStrSlot, bool) {
        let mut current = self.canonical();
        let mut string = None;
        let mut repr = false;
        loop {
            string = string.or(current.declared_str_slot);
            repr |= current.declares_repr;
            match current.bases() {
                ExceptionBaseSpec::Root => {
                    return (string.expect("exception root must declare str"), repr);
                }
                ExceptionBaseSpec::One(parent) | ExceptionBaseSpec::Two(parent, _) => {
                    current = parent.spec();
                }
            }
        }
    }

    pub(crate) const fn since_python_minor(mut self, minimum_python_minor: u32) -> Self {
        self.minimum_python_minor = minimum_python_minor;
        self
    }

    pub(crate) const fn renamed_in_python_minor(
        mut self,
        minor: u32,
        former: &'static str,
    ) -> Self {
        self.former_name = Some((former, minor));
        self
    }

    pub(crate) const fn on_windows_only(mut self) -> Self {
        self.windows_only = true;
        self
    }

    /// The schema spelling, preserving compatibility aliases.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The class `__name__`/`__qualname__` on the target Python minor.
    pub fn class_name(&'static self, target_minor: u32) -> &'static str {
        match self.canonical().former_name {
            Some((former, minor)) if target_minor < minor => former,
            _ => self.canonical().name,
        }
    }

    /// Whether string boundaries resolve `name()` to this row.
    pub const fn name_lookup(&self) -> bool {
        self.name_lookup
    }

    /// Builtins namespace availability, using the explicit binding declaration
    /// and target rather than host facts. Class origin is a separate fact.
    /// Runtime layout and canonical identity remain available independently of
    /// whether the target Python version and platform expose this binding.
    pub const fn public_name(&self, target_minor: u32, is_windows: bool) -> Option<&'static str> {
        if !self.builtin_binding
            || target_minor < self.minimum_python_minor
            || (self.windows_only && !is_windows)
        {
            None
        } else {
            Some(self.name)
        }
    }

    #[cfg(test)]
    const fn is_alias(&self) -> bool {
        matches!(self.definition, BuiltinExceptionDefinition::Alias { .. })
    }

    /// Resolve aliases to the one row that owns hierarchy and storage.
    fn canonical(&self) -> &'static BuiltinExceptionSpec {
        self.kind().spec()
    }

    pub const fn canonical_name(&self) -> &'static str {
        self.kind().name()
    }

    /// The typed identity of the class this row or alias names.
    pub const fn kind(&self) -> BuiltinExc {
        match self.definition {
            BuiltinExceptionDefinition::Canonical { kind, .. }
            | BuiltinExceptionDefinition::Alias { canonical: kind } => kind,
        }
    }

    pub fn bases(&'static self) -> ExceptionBaseSpec {
        match self.canonical().definition {
            BuiltinExceptionDefinition::Canonical { bases, .. } => bases,
            BuiltinExceptionDefinition::Alias { .. } => {
                unreachable!("canonical exception row cannot be an alias")
            }
        }
    }

    pub fn layout_root(&'static self) -> ExceptionLayoutRoot {
        match self.canonical().definition {
            BuiltinExceptionDefinition::Canonical {
                introduced_layout_root: Some(root),
                ..
            } => root,
            BuiltinExceptionDefinition::Canonical {
                bases: ExceptionBaseSpec::Root,
                introduced_layout_root: None,
                ..
            } => ExceptionLayoutRoot::Base,
            BuiltinExceptionDefinition::Canonical {
                bases: ExceptionBaseSpec::One(parent) | ExceptionBaseSpec::Two(parent, _),
                introduced_layout_root: None,
                ..
            } => parent.spec().layout_root(),
            BuiltinExceptionDefinition::Alias { .. } => {
                unreachable!("canonical exception row cannot be an alias")
            }
        }
    }

    pub fn layout(&'static self) -> ExceptionLayoutKind {
        self.layout_root().kind()
    }

    /// Only the canonical class that introduces a non-base physical layout is
    /// explicitly tagged. Descendants inherit the root through their base.
    pub fn introduced_layout_root(&'static self) -> Option<ExceptionLayoutRoot> {
        match self.definition {
            BuiltinExceptionDefinition::Canonical {
                introduced_layout_root,
                ..
            } => introduced_layout_root,
            BuiltinExceptionDefinition::Alias { .. } => None,
        }
    }
}

#[path = "exception_kinds_generated.rs"]
mod exception_kinds_generated;
use exception_kinds_generated::{BUILTIN_EXCEPTION_SPECS, builtin_exception_alias};
pub use exception_kinds_generated::{
    BuiltinExc, ExcKind, ExceptionTypedField, MODULE_EXCEPTION_SPECS, ModuleExc, ModuleExcOwner,
    ModuleExceptionSpec,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_exception_namespace_projects_target_version_and_platform() {
        for minor in [12, 13, 14, 99] {
            for is_windows in [false, true] {
                let names: std::collections::HashSet<_> = builtin_exception_specs()
                    .iter()
                    .filter_map(|spec| spec.public_name(minor, is_windows))
                    .collect();
                assert_eq!(names.contains("PythonFinalizationError"), minor >= 13);
                assert_eq!(names.contains("WindowsError"), is_windows);
                assert!(names.contains("EnvironmentError"));
                assert!(names.contains("IOError"));
                assert!(names.contains("OSError"));
                for internal in ["CancelledError", "UnsupportedOperation", "_DeadlockError"] {
                    assert!(!names.contains(internal));
                }
                for spec in builtin_exception_specs() {
                    // Native module classes such as `binascii.Error` are reached
                    // only by their `BuiltinExc`, never by their bare `__name__`.
                    let by_name = builtin_exception_spec(spec.name());
                    if spec.name_lookup {
                        assert_eq!(by_name, Some(spec));
                    } else {
                        assert_ne!(by_name, Some(spec));
                    }
                    if spec.module() != "builtins" {
                        assert!(!names.contains(spec.name()));
                    } else if !matches!(spec.name(), "PythonFinalizationError" | "WindowsError") {
                        assert!(names.contains(spec.name()));
                    }
                }
            }
        }
        assert!(
            builtin_exception_specs()
                .iter()
                .all(|spec| spec.public_name(11, true).is_none())
        );
        assert_eq!(
            builtin_exception_spec("WindowsError")
                .unwrap()
                .canonical_name(),
            "OSError"
        );
    }

    #[test]
    fn layouts_are_dense_and_field_tables_match_policies() {
        for (raw, kind) in ExceptionLayoutKind::ALL.iter().copied().enumerate() {
            assert_eq!(kind as usize, raw);
            let policies = kind.field_policies();
            for policy in policies {
                assert!(!policy.python_name.is_empty());
            }
            assert_eq!(
                kind.tail_word_count(),
                policies
                    .iter()
                    .filter(|policy| policy.storage != ExceptionFieldStorage::RuntimeMessage)
                    .count()
            );
        }
        assert_eq!(ExceptionLayoutKind::from_u8(10), None);
        assert_eq!(
            ExceptionLayoutKind::ALL
                .iter()
                .copied()
                .map(|kind| kind.field_policies().len())
                .max(),
            Some(MAX_EXCEPTION_TYPED_FIELDS)
        );
        assert_eq!(
            ExceptionLayoutKind::ALL
                .iter()
                .copied()
                .map(ExceptionLayoutKind::tail_word_count)
                .max(),
            Some(MAX_EXCEPTION_TYPED_TAIL_WORDS)
        );
    }

    #[test]
    fn typed_descendants_and_aliases_share_one_layout_authority() {
        assert_eq!(
            builtin_exception_spec("TabError").map(|spec| spec.layout()),
            Some(ExceptionLayoutKind::Syntax)
        );
        assert_eq!(
            builtin_exception_spec("ModuleNotFoundError").map(|spec| spec.layout()),
            Some(ExceptionLayoutKind::Import)
        );
        assert_eq!(
            builtin_exception_spec("UnicodeError").map(|spec| spec.layout()),
            Some(ExceptionLayoutKind::Base)
        );
        assert_eq!(
            builtin_exception_spec("UnicodeTranslateError").map(|spec| spec.layout()),
            Some(ExceptionLayoutKind::Unicode)
        );
        for name in ["OSError", "IOError", "EnvironmentError", "WindowsError"] {
            assert_eq!(
                builtin_exception_spec(name).map(|spec| spec.layout()),
                Some(ExceptionLayoutKind::OSError)
            );
        }
        assert_eq!(
            builtin_exception_spec("UnboundLocalError").map(|spec| spec.layout()),
            Some(ExceptionLayoutKind::NameError)
        );
        assert_eq!(builtin_exception_spec("UserException"), None);
        let deadlock = builtin_exception_spec("_DeadlockError").unwrap();
        assert_eq!(
            deadlock.bases(),
            ExceptionBaseSpec::One(BuiltinExc::RuntimeError)
        );
        assert_eq!(deadlock.module(), "_frozen_importlib");
        assert_eq!(deadlock.layout(), ExceptionLayoutKind::Base);
        assert!(deadlock.is_heap_type());
        assert_eq!(
            builtin_exception_spec("UnicodeDecodeError").map(|spec| spec.layout_root()),
            Some(ExceptionLayoutRoot::UnicodeDecodeError)
        );
        assert_eq!(
            builtin_exception_spec("UnicodeEncodeError").map(|spec| spec.layout_root()),
            Some(ExceptionLayoutRoot::UnicodeEncodeError)
        );
        assert_eq!(
            builtin_exception_spec("UnicodeTranslateError").map(|spec| spec.layout_root()),
            Some(ExceptionLayoutRoot::UnicodeTranslateError)
        );
        assert_eq!(
            ExceptionLayoutRoot::UnicodeDecodeError.kind(),
            ExceptionLayoutRoot::UnicodeEncodeError.kind()
        );
    }

    #[test]
    fn cpython_312_special_field_policies_are_explicit() {
        let group = ExceptionLayoutKind::Group.field_policies();
        assert!(
            group
                .iter()
                .all(|policy| !policy.writable && !policy.deletable)
        );
        assert_eq!(group[0].storage, ExceptionFieldStorage::RuntimeMessage);
        assert_eq!(
            ExceptionLayoutKind::Group
                .tail_policies()
                .iter()
                .map(|policy| policy.field)
                .collect::<std::vec::Vec<_>>(),
            [ExceptionTypedField::GroupExceptions]
        );

        let name_from = ExceptionLayoutKind::Import
            .field_policy(ExceptionTypedField::ImportNameFrom)
            .expect("ImportError name_from field");
        assert!(name_from.writable && name_from.deletable);
        assert!(name_from.constructor_keyword);
        assert_eq!(name_from.missing_read, ExceptionMissingRead::None);

        let unicode_object = ExceptionLayoutKind::Unicode
            .field_policy(ExceptionTypedField::UnicodeObject)
            .expect("Unicode object field");
        assert!(!unicode_object.constructor_keyword);

        let written = ExceptionLayoutKind::OSError
            .field_policy(ExceptionTypedField::OSErrorCharactersWritten)
            .expect("OSError characters_written policy");
        assert_eq!(written.storage, ExceptionFieldStorage::PySsize);
        assert!(written.writable && written.deletable);
        assert!(!written.constructor_keyword);
        assert_eq!(written.missing_read, ExceptionMissingRead::AttributeError);

        assert_eq!(
            ExceptionLayoutKind::AttributeError
                .field_policies()
                .iter()
                .map(|policy| policy.field)
                .collect::<std::vec::Vec<_>>(),
            [
                ExceptionTypedField::AttributeErrorObject,
                ExceptionTypedField::AttributeErrorName,
            ]
        );
    }

    #[test]
    fn keyword_owner_exists_exactly_for_layouts_with_keyword_fields() {
        for kind in ExceptionLayoutKind::ALL {
            assert_eq!(
                kind.constructor_keyword_owner().is_some(),
                kind.constructor_keyword_policies().next().is_some(),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn hierarchy_and_aliases_share_the_schema() {
        let mut names = std::collections::HashSet::new();
        for spec in builtin_exception_specs() {
            assert!(
                names.insert((spec.module(), spec.name)),
                "duplicate schema row: {}.{}",
                spec.module(),
                spec.name
            );
            assert_eq!(spec.kind().spec().name, spec.canonical_name());
            if spec.name_lookup {
                assert!(
                    builtin_exception_spec(spec.canonical_name()).is_some(),
                    "missing canonical row: {}",
                    spec.canonical_name()
                );
            }
            assert!(!spec.canonical().is_alias(), "alias chain: {}", spec.name);
            if spec.bases() == ExceptionBaseSpec::Root {
                assert_eq!(spec.kind(), BuiltinExc::BaseException);
            }
        }
        assert_eq!(
            builtin_exception_spec("BaseException").map(|spec| spec.bases()),
            Some(ExceptionBaseSpec::Root)
        );
        assert_eq!(
            builtin_exception_spec("ExceptionGroup").map(|spec| spec.bases()),
            Some(ExceptionBaseSpec::Two(
                BuiltinExc::BaseExceptionGroup,
                BuiltinExc::Exception
            ))
        );
        assert_eq!(
            builtin_exception_spec("IOError").map(|spec| spec.canonical_name()),
            Some("OSError")
        );
        assert_eq!(
            builtin_exception_spec("IOError").unwrap().canonical().name,
            "OSError"
        );
        assert_eq!(
            builtin_exception_spec("StatisticsError").map(|spec| spec.bases()),
            Some(ExceptionBaseSpec::One(BuiltinExc::ValueError))
        );
        let module_exceptions: std::collections::BTreeSet<_> = builtin_exception_specs()
            .iter()
            .filter(|spec| spec.module() != "builtins")
            .map(|spec| (spec.name(), spec.module()))
            .collect();
        assert_eq!(
            module_exceptions,
            std::collections::BTreeSet::from([
                ("CancelledError", "asyncio.exceptions"),
                ("StatisticsError", "statistics"),
                ("PickleError", "_pickle"),
                ("PicklingError", "_pickle"),
                ("UnpicklingError", "_pickle"),
                ("UnsupportedOperation", "_io"),
                ("_DeadlockError", "_frozen_importlib"),
                ("gaierror", "socket"),
                ("herror", "socket"),
                ("Error", "binascii"),
                ("Incomplete", "binascii"),
                ("ItimerError", "signal"),
            ])
        );
        // CPython 3.13 renamed `signal.itimer_error`; the row keeps both.
        let itimer = BuiltinExc::SignalItimerError.spec();
        assert_eq!(itimer.class_name(12), "itimer_error");
        assert_eq!(itimer.class_name(13), "ItimerError");
        assert_eq!(itimer.class_name(15), "ItimerError");
        assert_eq!(
            BuiltinExc::OSError.spec().class_name(12),
            BuiltinExc::OSError.spec().name()
        );
        assert_eq!(
            builtin_exception_spec("SyntaxError").and_then(|spec| spec.introduced_layout_root()),
            Some(ExceptionLayoutRoot::SyntaxError)
        );
        assert_eq!(
            builtin_exception_spec("TabError").and_then(|spec| spec.introduced_layout_root()),
            None
        );
        assert_eq!(
            builtin_exception_spec("IOError").and_then(|spec| spec.introduced_layout_root()),
            None
        );
        assert_eq!(
            builtin_exception_spec("UnicodeEncodeError")
                .and_then(|spec| spec.introduced_layout_root()),
            Some(ExceptionLayoutRoot::UnicodeEncodeError)
        );
        assert_eq!(
            builtin_exception_spec("IOError").map(|spec| spec.bases()),
            Some(ExceptionBaseSpec::One(BuiltinExc::Exception))
        );
        assert_eq!(builtin_exception_spec("NotAnException"), None);
    }
}
