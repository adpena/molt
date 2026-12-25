//! Canonical typed builtin-exception payload layouts.
//!
//! CPython's builtin exceptions share the `BaseException` prefix, but nine
//! layout families append typed state.  Runtime payload allocation, attribute
//! semantics, and the CPython ABI projection all consume this table so the
//! field order and class-to-layout mapping cannot drift independently.

impl TryFrom<ExceptionTypedField> for crate::NameId {
    type Error = ();

    fn try_from(field: ExceptionTypedField) -> Result<Self, Self::Error> {
        use ExceptionTypedField as Field;
        Ok(match field {
            Field::AttributeErrorName => crate::NameId::Name,
            Field::AttributeErrorObject => crate::NameId::Obj,
            Field::GroupExceptions => crate::NameId::Exceptions,
            Field::GroupMessage => crate::NameId::Message,
            Field::ImportMessage => crate::NameId::Msg,
            Field::ImportName => crate::NameId::Name,
            Field::ImportNameFrom => crate::NameId::NameFrom,
            Field::ImportPath => crate::NameId::Path,
            Field::NameErrorName => crate::NameId::Name,
            Field::OSErrorCharactersWritten => crate::NameId::CharactersWritten,
            Field::OSErrorErrno => crate::NameId::Errno,
            Field::OSErrorFilename => crate::NameId::Filename,
            Field::OSErrorFilename2 => crate::NameId::Filename2,
            Field::OSErrorStrError => crate::NameId::Strerror,
            Field::OSErrorWinError => crate::NameId::Winerror,
            Field::StopIterationValue => crate::NameId::Value,
            Field::SyntaxEndLineNumber => crate::NameId::EndLineno,
            Field::SyntaxEndOffset => crate::NameId::EndOffset,
            Field::SyntaxFilename => crate::NameId::Filename,
            Field::SyntaxLineNumber => crate::NameId::Lineno,
            Field::SyntaxMetadata => crate::NameId::MetadataPrivate,
            Field::SyntaxMessage => crate::NameId::Msg,
            Field::SyntaxOffset => crate::NameId::Offset,
            Field::SyntaxPrintFileAndLine => crate::NameId::PrintFileAndLine,
            Field::SyntaxText => crate::NameId::Text,
            Field::SystemExitCode => crate::NameId::Code,
            Field::UnicodeEncoding => crate::NameId::Encoding,
            Field::UnicodeEnd => crate::NameId::End,
            Field::UnicodeObject => crate::NameId::Object,
            Field::UnicodeReason => crate::NameId::Reason,
            Field::UnicodeStart => crate::NameId::Start,
            Field::GroupExceptionsRepr => return Err(()),
        })
    }
}

impl TryFrom<ExceptionAttributeField> for crate::NameId {
    type Error = ();

    fn try_from(field: ExceptionAttributeField) -> Result<Self, Self::Error> {
        use ExceptionAttributeField as Field;
        Ok(match field {
            Field::Dictionary => crate::NameId::DunderDict,
            Field::Args => crate::NameId::Args,
            Field::Traceback => crate::NameId::DunderTraceback,
            Field::Context => crate::NameId::DunderContext,
            Field::Cause => crate::NameId::DunderCause,
            Field::SuppressContext => crate::NameId::DunderSuppressContext,
            Field::Typed(field) => Self::try_from(field)?,
        })
    }
}

/// An absent object member: the pending word, not None (`del` writes it back).
pub const EXCEPTION_FIELD_MISSING_BITS: u64 = crate::box_pending_bits() as u64;

/// The word slot that holds `field` in an exception of `layout`: the message
/// slot for a message alias, else its position in the typed tail. None when
/// the layout has no such member.
pub const fn exception_field_slot(
    layout: ExceptionLayoutKind,
    field: ExceptionTypedField,
) -> Option<ExceptionPayloadSlot> {
    let policies = layout.field_policies();
    let mut tail = 0;
    let mut index = 0;
    while index < policies.len() {
        let policy = &policies[index];
        let message = matches!(policy.storage, ExceptionFieldStorage::RuntimeMessage);
        if policy.field as u8 == field as u8 {
            return Some(if message {
                ExceptionPayloadSlot::MSG
            } else {
                ExceptionPayloadSlot::tail(tail)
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

/// The location tuple accepted by the Python 3.15 SyntaxError constructor.
pub const SYNTAX_LOCATION_FIELDS: [ExceptionTypedField; 7] = [
    ExceptionTypedField::SyntaxFilename,
    ExceptionTypedField::SyntaxLineNumber,
    ExceptionTypedField::SyntaxOffset,
    ExceptionTypedField::SyntaxText,
    ExceptionTypedField::SyntaxEndLineNumber,
    ExceptionTypedField::SyntaxEndOffset,
    ExceptionTypedField::SyntaxMetadata,
];
pub const SYNTAX_LOCATION_REQUIRED_FIELDS: usize = 4;

pub enum SyntaxLocationError {
    TooFew(usize),
    TooMany(usize),
    MissingEndOffset,
}

impl core::fmt::Display for SyntaxLocationError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooFew(count) => write!(
                formatter,
                "function takes at least {SYNTAX_LOCATION_REQUIRED_FIELDS} arguments ({count} given)"
            ),
            Self::TooMany(count) => write!(
                formatter,
                "function takes at most {} arguments ({count} given)",
                SYNTAX_LOCATION_FIELDS.len()
            ),
            Self::MissingEndOffset => {
                formatter.write_str("end_offset must be provided when end_lineno is provided")
            }
        }
    }
}

pub fn syntax_location_error(count: usize) -> Option<SyntaxLocationError> {
    if count < SYNTAX_LOCATION_REQUIRED_FIELDS {
        Some(SyntaxLocationError::TooFew(count))
    } else if count > SYNTAX_LOCATION_FIELDS.len() {
        Some(SyntaxLocationError::TooMany(count))
    } else if count == SYNTAX_LOCATION_REQUIRED_FIELDS + 1 {
        Some(SyntaxLocationError::MissingEndOffset)
    } else {
        None
    }
}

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

impl ExceptionLayoutKind {
    pub const fn tail_word_count(self) -> usize {
        let policies = self.field_policies();
        let mut count = 0;
        let mut index = 0;
        while index < policies.len() {
            if !matches!(
                policies[index].storage,
                ExceptionFieldStorage::RuntimeMessage
            ) {
                count += 1;
            }
            index += 1;
        }
        count
    }

    pub const fn payload_bytes(self) -> usize {
        core::mem::size_of::<ExceptionPrefix>()
            + self.tail_word_count() * core::mem::size_of::<u64>()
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
            .find(|policy| policy.python_name == Some(python_name))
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
    pub python_name: Option<&'static str>,
    pub storage: ExceptionFieldStorage,
    pub writable: bool,
    pub deletable: bool,
    /// Accepted by the declaring builtin's constructor as a keyword.
    pub constructor_keyword: bool,
    pub missing_read: ExceptionMissingRead,
}

impl ExceptionFieldPolicy {
    pub fn diagnostic_name(&self) -> &'static str {
        self.python_name.unwrap_or("private exception field")
    }
}

/// Python-visible field identity shared by runtime and native C declarations.
/// Reserved physical notes metadata deliberately has no attribute declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionDescriptorKind {
    Member,
    GetSet,
}

impl ExceptionAttributeField {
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
    pub name: crate::NameId,
}

impl ExceptionLayoutRoot {
    /// Only the declaring root publishes these entries. Descendants inherit
    /// through their real MRO.
    pub fn attribute_declarations(self) -> impl Iterator<Item = ExceptionAttributeDeclaration> {
        ExceptionAttributeField::BASE
            .into_iter()
            .filter(move |_| self == Self::Base)
            .chain(self.kind().field_policies().iter().filter_map(|policy| {
                policy.python_name?;
                Some(ExceptionAttributeField::Typed(policy.field))
            }))
            .map(|field| ExceptionAttributeDeclaration {
                field,
                name: crate::NameId::try_from(field)
                    .expect("generated public exception attribute has a runtime name"),
            })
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionReprSlot {
    Base,
    Group,
}

/// The body that a builtin's own `__new__` runs, as CPython's `tp_new`. One
/// body may make the instances of a class only when both have the same slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionNewSlot {
    Base,
    Group,
    OSError,
    MemoryError,
}

/// What a `tp_new` body leaves in a new instance, before any `__init__`. The
/// `[new_slot_stores]` table of `runtime/exception_kinds.toml` gives each slot
/// its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionNewStores {
    /// The positional arguments.
    Args,
    /// The arguments, but nothing for the exact class of the slot.
    ArgsOfSubclass,
    /// The arguments and the typed members, or nothing when a Python
    /// `__init__` reads the call.
    AllUnlessPythonInit,
    /// The arguments and the typed members.
    All,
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
    declared_new_slot: Option<ExceptionNewSlot>,
    declared_str_slot: Option<ExceptionStrSlot>,
    declared_repr_slot: Option<ExceptionReprSlot>,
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
        declared_new_slot: None,
        declared_str_slot: None,
        declared_repr_slot: None,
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
        declared_new_slot: None,
        declared_str_slot: None,
        declared_repr_slot: None,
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

    pub(crate) const fn with_new_slot(mut self, slot: ExceptionNewSlot) -> Self {
        self.declared_new_slot = Some(slot);
        self
    }

    pub(crate) const fn with_str_slot(mut self, slot: ExceptionStrSlot) -> Self {
        self.declared_str_slot = Some(slot);
        self
    }

    pub(crate) const fn with_repr_slot(mut self, slot: ExceptionReprSlot) -> Self {
        self.declared_repr_slot = Some(slot);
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

    pub fn declared_new_slot(&'static self) -> Option<ExceptionNewSlot> {
        self.canonical().declared_new_slot
    }

    /// The slot of the class, its own or the one of its layout base.
    pub fn effective_new_slot(&'static self) -> ExceptionNewSlot {
        let mut current = self.canonical();
        loop {
            if let Some(slot) = current.declared_new_slot {
                return slot;
            }
            current = match current.bases() {
                ExceptionBaseSpec::Root => unreachable!("the root declares its new slot"),
                ExceptionBaseSpec::One(parent) | ExceptionBaseSpec::Two(parent, _) => parent.spec(),
            };
        }
    }

    pub fn declared_repr_slot(&'static self) -> Option<ExceptionReprSlot> {
        self.canonical().declared_repr_slot
    }

    /// Effective immutable builtin slots, including inherited declarations.
    /// Cold exception reporting needs these before runtime dictionaries exist;
    /// dictionary publication still uses only the declarations above.
    pub fn effective_render_slots(&'static self) -> (ExceptionStrSlot, ExceptionReprSlot) {
        let mut current = self.canonical();
        let mut string = None;
        let mut repr = None;
        loop {
            string = string.or(current.declared_str_slot);
            repr = repr.or(current.declared_repr_slot);
            match current.bases() {
                ExceptionBaseSpec::Root => {
                    return (
                        string.expect("exception root must declare str"),
                        repr.expect("exception root must declare repr"),
                    );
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
pub(crate) use exception_kinds_generated::EXCEPTION_PAYLOAD_ABI;
use exception_kinds_generated::{BUILTIN_EXCEPTION_SPECS, builtin_exception_alias};
pub use exception_kinds_generated::{
    BuiltinExc, EXCEPTION_FIXED_WORDS, EXCEPTION_PY_SSIZE_MISSING, ExcKind,
    ExceptionAttributeField, ExceptionLayoutKind, ExceptionLayoutRoot, ExceptionPayloadSlot,
    ExceptionPrefix, ExceptionTypedField, MODULE_EXCEPTION_SPECS, ModuleExc, ModuleExcOwner,
    ModuleExceptionSpec,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_exception_namespace_projects_target_version_and_platform() {
        for minor in [12, 13, 14, 15, 99] {
            for is_windows in [false, true] {
                let names: std::collections::HashSet<_> = builtin_exception_specs()
                    .iter()
                    .filter_map(|spec| spec.public_name(minor, is_windows))
                    .collect();
                assert_eq!(names.contains("PythonFinalizationError"), minor >= 13);
                assert_eq!(names.contains("ImportCycleError"), minor >= 15);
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
                    } else if !matches!(
                        spec.name(),
                        "PythonFinalizationError" | "ImportCycleError" | "WindowsError"
                    ) {
                        assert!(names.contains(spec.name()), "{}", spec.name());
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
                assert!(policy.python_name.is_none_or(|name| !name.is_empty()));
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
    fn cpython_315_special_field_policies_are_explicit() {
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
            [
                ExceptionTypedField::GroupExceptions,
                ExceptionTypedField::GroupExceptionsRepr
            ]
        );

        assert!(crate::NameId::try_from(ExceptionTypedField::GroupExceptionsRepr).is_err());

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
