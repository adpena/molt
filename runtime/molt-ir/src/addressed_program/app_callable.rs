use crate::FunctionIR;
use crate::python_builtin_callables_generated::{
    PYTHON_BUILTIN_CALLABLES, python_builtin_callable,
};
use crate::runtime_callable_symbols::RuntimeFnSet;
use crate::runtime_fn_generated::RuntimeFn;
use crate::tir::simple_def_use::visit_simple_ir_defined_names;
use std::collections::{BTreeMap, BTreeSet};

/// Backend-independent, possible runtime-callable reachability. These edges
/// retain targets; they never specialize a mutable Python binding.
#[derive(Default)]
pub struct AppCallableRequirements {
    pub builtin_trampolines: BTreeSet<RuntimeFn>,
    /// Namespace publication exposes only providers admitted by the target;
    /// unlike actual global lookups, these are not mandatory profile roots.
    pub builtin_namespace_trampolines: BTreeSet<RuntimeFn>,
    pub intrinsic_entries: BTreeSet<RuntimeFn>,
    /// Exact compiled Python bodies admitted by compiler-owned GPU metadata.
    /// These are application functions, never runtime/staticlib imports.
    pub compiled_body_symbols: BTreeSet<String>,
}

fn builtin_callable_family() -> impl Iterator<Item = RuntimeFn> {
    PYTHON_BUILTIN_CALLABLES.iter().map(|spec| spec.runtime)
}

impl AppCallableRequirements {
    fn record_builtin_lookup(&mut self, name: Option<&str>) {
        if let Some(name) = name {
            if let Some(spec) = python_builtin_callable(name) {
                self.builtin_trampolines.insert(spec.runtime);
            }
        } else {
            self.builtin_trampolines.extend(builtin_callable_family());
        }
    }

    fn into_entries(self) -> BTreeSet<RuntimeFn> {
        let mut entries = self.intrinsic_entries;
        entries.extend(self.builtin_trampolines);
        entries.extend(self.builtin_namespace_trampolines);
        entries
    }
}

use super::visit_gpu_descriptor_body_symbols;

/// A local builtin lookup has either a typed operation or an unresolved
/// runtime spelling. The latter remains conditional on current membership.
enum BuiltinUse {
    Lookup,
    Publication,
}

struct BuiltinSite {
    kind: BuiltinUse,
    runtime_spelling: Option<Box<str>>,
    name: Option<Box<str>>,
}

pub struct FunctionCallableFacts {
    intrinsic_entries: BTreeSet<RuntimeFn>,
    builtins: Vec<BuiltinSite>,
}

impl FunctionCallableFacts {
    pub fn of(function: &FunctionIR) -> Self {
        use crate::OpKind;
        let mut intrinsic_entries = BTreeSet::new();
        let mut builtins = Vec::new();
        let mut definitions = BTreeMap::<&str, usize>::new();
        let needs_literals = function.ops.iter().any(|op| {
            matches!(op.kind, OpKind::ModuleCacheSet | OpKind::ModuleGetGlobal)
                || op.kind == OpKind::Call
                    && op.s_value.as_deref().is_some_and(|name| {
                        matches!(
                            name,
                            "molt_module_cache_set"
                                | "module_cache_set"
                                | "molt_module_get_global"
                                | "module_get_global"
                        )
                    })
        });
        if needs_literals {
            for name in &function.params {
                *definitions.entry(name).or_default() += 1;
            }
            for op in &function.ops {
                visit_simple_ir_defined_names(op, |name| {
                    *definitions.entry(name).or_default() += 1;
                });
            }
        }
        let const_strings: BTreeMap<&str, &str> = if needs_literals {
            function
                .ops
                .iter()
                .filter_map(|op| {
                    if op.kind == OpKind::ConstStr
                        && definitions.get(op.out.as_deref()?) == Some(&1)
                    {
                        Some((op.out.as_deref()?, op.s_value.as_deref()?))
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        for op in &function.ops {
            if matches!(op.kind, OpKind::ConstStr | OpKind::BuiltinFunc)
                && let Some(entry) = op.s_value.as_deref().and_then(|name| {
                    let name = name.strip_prefix('_').unwrap_or(name);
                    name.starts_with("molt_")
                        .then(|| RuntimeFn::from_symbol(name))
                        .flatten()
                })
            {
                intrinsic_entries.insert(entry);
            }
            if let Some(entry) = op
                .cold()
                .runtime_symbol
                .as_deref()
                .and_then(RuntimeFn::from_symbol)
            {
                intrinsic_entries.insert(entry);
            }
            let (kind, runtime_spelling, argument) = match (op.kind, op.s_value.as_deref()) {
                (OpKind::ModuleCacheSet, _) => (BuiltinUse::Publication, None, 0),
                (OpKind::ModuleGetGlobal, _) => (BuiltinUse::Lookup, None, 1),
                (OpKind::Call, Some(name @ ("molt_module_cache_set" | "module_cache_set"))) => {
                    (BuiltinUse::Publication, Some(Box::from(name)), 0)
                }
                (OpKind::Call, Some(name @ ("molt_module_get_global" | "module_get_global"))) => {
                    (BuiltinUse::Lookup, Some(Box::from(name)), 1)
                }
                _ => continue,
            };
            let name = op
                .args
                .as_deref()
                .and_then(|args| args.get(argument))
                .and_then(|name| {
                    const_strings
                        .get(name.as_str())
                        .map(|name| Box::from(*name))
                });
            builtins.push(BuiltinSite {
                kind,
                runtime_spelling,
                name,
            });
        }
        Self {
            intrinsic_entries,
            builtins,
        }
    }

    pub fn contribute(
        &self,
        requirements: &mut AppCallableRequirements,
        defines: impl Fn(&str) -> bool,
    ) {
        requirements
            .intrinsic_entries
            .extend(self.intrinsic_entries.iter().copied());
        for site in &self.builtins {
            if site.runtime_spelling.as_deref().is_some_and(&defines) {
                continue;
            }
            let name = site.name.as_deref();
            match site.kind {
                BuiltinUse::Lookup => requirements.record_builtin_lookup(name),
                BuiltinUse::Publication => requirements.builtin_namespace_trampolines.extend(
                    PYTHON_BUILTIN_CALLABLES
                        .iter()
                        .filter(|spec| {
                            name.is_none()
                                || name == Some("builtins")
                                || name == Some(spec.python_module)
                        })
                        .map(|spec| spec.runtime),
                ),
            }
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.intrinsic_entries.len()
            * (std::mem::size_of::<RuntimeFn>() + 3 * std::mem::size_of::<usize>())
            + self.builtins.capacity() * std::mem::size_of::<BuiltinSite>()
            + self
                .builtins
                .iter()
                .map(|site| {
                    site.runtime_spelling.as_ref().map_or(0, |name| name.len())
                        + site.name.as_ref().map_or(0, |name| name.len())
                })
                .sum::<usize>()
    }
}

/// One collector for native app resolvers and WASM imports/table/resolvers.
pub fn collect_app_callable_requirements(functions: &[FunctionIR]) -> AppCallableRequirements {
    let defined: BTreeSet<&str> = functions.iter().map(|f| f.name.as_str()).collect();
    let mut requirements = AppCallableRequirements::default();
    for function in functions {
        visit_gpu_descriptor_body_symbols(function, |symbol| {
            assert!(
                defined.contains(symbol),
                "GPU body identity names an absent application function: {symbol}"
            );
            requirements.compiled_body_symbols.insert(symbol.to_owned());
        });
        FunctionCallableFacts::of(function)
            .contribute(&mut requirements, |name| defined.contains(name));
    }
    requirements
}

/// What one app-resolver entry names. A runtime callable is a staticlib
/// symbol with an execution ABI; a compiled body is an application function
/// this program defines. The two are different identities and are never
/// told apart by their spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AppCallableKind {
    /// A runtime entry, by its typed identity (HF-821 B1).
    RuntimeCallable(crate::runtime_fn_generated::RuntimeFn),
    CompiledBody,
}

/// The per-app callable manifest: every name the app resolver answers, with
/// its kind. Both native resolvers (Cranelift and LLVM) and the batch worker's
/// job transport read this one record.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppCallableManifest {
    pub runtime_callables: BTreeSet<RuntimeFn>,
    pub compiled_bodies: BTreeSet<String>,
}

impl AppCallableManifest {
    pub fn is_empty(&self) -> bool {
        self.runtime_callables.is_empty() && self.compiled_bodies.is_empty()
    }

    pub fn len(&self) -> usize {
        self.runtime_callables.len() + self.compiled_bodies.len()
    }

    /// Every entry with its kind, in unsigned-byte name order: the order the
    /// resolver's binary search requires. A name of both kinds is a compiler
    /// defect and panics.
    pub fn entries(&self) -> BTreeMap<&str, AppCallableKind> {
        let mut entries = BTreeMap::new();
        for &entry in &self.runtime_callables {
            entries.insert(entry.symbol(), AppCallableKind::RuntimeCallable(entry));
        }
        for name in &self.compiled_bodies {
            assert!(
                entries
                    .insert(name.as_str(), AppCallableKind::CompiledBody)
                    .is_none(),
                "app callable `{name}` is both a runtime callable and a compiled body"
            );
        }
        entries
    }

    /// Every name, of either kind.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.runtime_callables
            .iter()
            .map(|entry| entry.symbol())
            .chain(self.compiled_bodies.iter().map(String::as_str))
    }
}

/// Compute the per-app callable manifest, obtaining the linked runtime
/// staticlib's callable symbol set on demand and failing closed exactly when it
/// matters.
///
/// Native and browser package resolvers consume the same possible callable
/// requirements as WASM's table/import planner. Exact linked-staticlib symbol
/// membership excludes diagnostics and intrinsics absent from this profile.
///
/// Empty requirements keep backend probes independent of a staged symbol file;
/// nonempty requirements are collected once and then admitted once.
pub fn compute_app_callable_manifest_checked(
    functions: &[FunctionIR],
    environment: &crate::backend_environment::BackendEnvironment,
) -> AppCallableManifest {
    admit_app_callable_requirements(collect_app_callable_requirements(functions), environment)
}

pub fn admit_app_callable_requirements(
    mut requirements: AppCallableRequirements,
    environment: &crate::backend_environment::BackendEnvironment,
) -> AppCallableManifest {
    let compiled_bodies = std::mem::take(&mut requirements.compiled_body_symbols);
    let mut runtime_callables = requirements.into_entries();
    if !runtime_callables.is_empty() {
        let binding = crate::runtime_callable_symbols::RuntimeCallableSymbols::capture(environment);
        let symbols = binding.required_entries();
        runtime_callables.retain(|&entry| symbols.contains(entry));
    }
    AppCallableManifest {
        runtime_callables,
        compiled_bodies,
    }
}

pub fn compute_app_callable_manifest(
    functions: &[FunctionIR],
    runtime_callable_symbols: &RuntimeFnSet,
) -> AppCallableManifest {
    let mut requirements = collect_app_callable_requirements(functions);
    let compiled_bodies = std::mem::take(&mut requirements.compiled_body_symbols);
    let mut runtime_callables = requirements.into_entries();
    runtime_callables.retain(|&entry| runtime_callable_symbols.contains(entry));
    AppCallableManifest {
        runtime_callables,
        compiled_bodies,
    }
}
