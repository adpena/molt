//! The iterator kinds whose result tuple CPython reuses, and the rule each one
//! follows (HF-1210). CPython decides each reuse with
//! `_PyObject_IsUniquelyReferenced`; a census of the pinned 3.15.2 sources
//! finds two rules and these ten kinds (the OrderedDict items iterator is the
//! eleventh, HF-1209). `molt-runtime`'s `seq_access` implements the rules.

/// How a kind reuses its result tuple.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResultCachePolicy {
    /// Rule F. The constructor creates the cache as `(None,) * len`. A step
    /// fills the cache only while the iterator is its sole owner; otherwise
    /// the step fills a fresh tuple that it does not store. The cache never
    /// changes after construction, so exhaustion and errors keep it, and only
    /// the iterator's deallocation releases it.
    FreshOnShared,
    /// Rule S. The first step creates the cache and stores it. A later step
    /// fills the cache while the iterator is its sole owner; otherwise the
    /// step copies the cache, stores the copy in its place and fills the
    /// copy. Exhaustion keeps the cache.
    StateTuple,
}

/// A kind, passed across the satellite bridge as its `u32` discriminant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum ResultCacheKind {
    /// `zip_next`, Python/bltinmodule.c:3281.
    Zip = 0,
    /// `enum_next` and `enum_next_long`, Objects/enumobject.c:216 and 258.
    Enumerate = 1,
    /// `dictiter_iternextitem`, Objects/dictobject.c:6138.
    DictItems = 2,
    /// `dictreviter_iternext`, Objects/dictobject.c:6289.
    DictItemsReversed = 3,
    /// `pairwise_next`, Modules/itertoolsmodule.c:380.
    Pairwise = 4,
    /// `zip_longest_next_lock_held`, Modules/itertoolsmodule.c:3973.
    ZipLongest = 5,
    /// `product_next_lock_held`, Modules/itertoolsmodule.c:2219.
    Product = 6,
    /// `combinations_next_lock_held`, Modules/itertoolsmodule.c:2454.
    Combinations = 7,
    /// `cwr_next`, Modules/itertoolsmodule.c:2708.
    CombinationsWithReplacement = 8,
    /// `permutations_next`, Modules/itertoolsmodule.c:2979.
    Permutations = 9,
}

impl ResultCacheKind {
    pub const fn policy(self) -> ResultCachePolicy {
        match self {
            Self::Zip
            | Self::Enumerate
            | Self::DictItems
            | Self::DictItemsReversed
            | Self::Pairwise
            | Self::ZipLongest => ResultCachePolicy::FreshOnShared,
            Self::Product
            | Self::Combinations
            | Self::CombinationsWithReplacement
            | Self::Permutations => ResultCachePolicy::StateTuple,
        }
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Zip,
            1 => Self::Enumerate,
            2 => Self::DictItems,
            3 => Self::DictItemsReversed,
            4 => Self::Pairwise,
            5 => Self::ZipLongest,
            6 => Self::Product,
            7 => Self::Combinations,
            8 => Self::CombinationsWithReplacement,
            9 => Self::Permutations,
            _ => return None,
        })
    }
}
