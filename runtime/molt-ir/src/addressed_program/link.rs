//! Link requirements of one function, captured before its operations retire.

use crate::intrinsic_names_generated::{INTRINSIC_SYMBOLS, canonical_intrinsic_name};
use crate::runtime_fn_generated::RuntimeFn;
use crate::tir::op_kinds_generated::{SimpleIrCallTargetRole, simpleir_call_target_role};
use crate::{FunctionIR, FunctionId, FunctionReferenceRole, OpKind};
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;

/// A source-owned spelling and the checks that depend on its current provider.
pub struct LinkSite {
    pub position: usize,
    pub symbol: Box<str>,
    pub callee: Option<FunctionId>,
    pub role: FunctionReferenceRole,
    pub direct_call: bool,
    pub shadowable_intrinsic: Option<RuntimeFn>,
}

pub struct FunctionLinkFacts {
    pub runtime_entries: BTreeSet<RuntimeFn>,
    pub sites: Vec<LinkSite>,
    gpu_bodies: Result<BTreeSet<Box<str>>, String>,
    builtin_callable_symbols: BTreeSet<Box<str>>,
}

const GPU_DESCRIPTOR_PUBLISHER: &str = RuntimeFn::GpuKernelDescriptorSet.symbol();

fn intrinsic(name: &str) -> Option<RuntimeFn> {
    let canonical = canonical_intrinsic_name(name);
    INTRINSIC_SYMBOLS
        .binary_search(&canonical)
        .ok()
        .and_then(|index| RuntimeFn::from_symbol(INTRINSIC_SYMBOLS[index]))
}

impl FunctionLinkFacts {
    pub fn of(function: &FunctionIR, symbol_of: impl Fn(FunctionId) -> Box<str>) -> Self {
        let mut runtime_entries = BTreeSet::new();
        let mut sites = Vec::new();
        let mut builtin_callable_symbols = BTreeSet::new();
        for (position, op) in function.ops.iter().enumerate() {
            if let Some(symbol) = builtin_callable_symbol(op) {
                builtin_callable_symbols.insert(symbol.into());
            }
            if let Some(symbol) = op.cold().runtime_symbol.as_deref()
                && INTRINSIC_SYMBOLS.binary_search(&symbol).is_ok()
                && let Some(runtime) = RuntimeFn::from_symbol(symbol)
            {
                runtime_entries.insert(runtime);
            }
            let role = op.kind.function_reference_role();
            let direct_call = op.kind == OpKind::Call;
            let literal = matches!(op.kind, OpKind::ConstStr | OpKind::BuiltinFunc);
            let shadowable = matches!(
                simpleir_call_target_role(op.kind),
                Some(SimpleIrCallTargetRole::ExternalOrRuntime)
            ) || op.kind.has_function_reference_s_value();
            let has_edge = matches!(
                role,
                FunctionReferenceRole::Optional | FunctionReferenceRole::Required
            );
            if !has_edge && !direct_call && !literal && !shadowable {
                continue;
            }
            let symbol = op
                .callee
                .map(&symbol_of)
                .or_else(|| op.s_value.as_deref().map(Box::from));
            let Some(symbol) = symbol else {
                continue;
            };
            let candidate = intrinsic(&symbol);
            if literal {
                runtime_entries.extend(candidate);
            }
            let shadowable_intrinsic = if shadowable && !literal {
                candidate
            } else {
                None
            };
            if has_edge || direct_call || shadowable_intrinsic.is_some() {
                sites.push(LinkSite {
                    position,
                    symbol,
                    callee: op.callee,
                    role,
                    direct_call,
                    shadowable_intrinsic,
                });
            }
        }
        let mut gpu_bodies = BTreeSet::new();
        let result = collect_gpu_descriptor_body_symbols(function, |symbol| {
            gpu_bodies.insert(Box::from(symbol));
        });
        Self {
            runtime_entries,
            sites,
            gpu_bodies: result.map(|()| gpu_bodies),
            builtin_callable_symbols,
        }
    }

    pub fn builtin_callable_symbols(&self) -> impl Iterator<Item = &str> {
        self.builtin_callable_symbols.iter().map(Box::as_ref)
    }

    pub fn gpu_body_symbols(
        &self,
        defines: impl FnOnce(&str) -> bool,
    ) -> impl Iterator<Item = &str> {
        let bodies = if defines(GPU_DESCRIPTOR_PUBLISHER) {
            None
        } else {
            Some(
                self.gpu_bodies
                    .as_ref()
                    .unwrap_or_else(|error| panic!("{error}")),
            )
        };
        bodies
            .into_iter()
            .flat_map(|bodies| bodies.iter().map(Box::as_ref))
    }

    pub(super) fn retained_bytes(&self) -> usize {
        // Each ordered tree entry owns its symbol and tree node storage.
        self.runtime_entries.len() * (size_of::<RuntimeFn>() + 3 * size_of::<usize>())
            + self.sites.capacity() * size_of::<LinkSite>()
            + self
                .sites
                .iter()
                .map(|site| site.symbol.len())
                .sum::<usize>()
            + match &self.gpu_bodies {
                Ok(bodies) => {
                    bodies.len() * (size_of::<Box<str>>() + 3 * size_of::<usize>())
                        + bodies.iter().map(|symbol| symbol.len()).sum::<usize>()
                }
                Err(error) => error.capacity(),
            }
            + self.builtin_callable_symbols.len() * (size_of::<Box<str>>() + 3 * size_of::<usize>())
            + self
                .builtin_callable_symbols
                .iter()
                .map(|symbol| symbol.len())
                .sum::<usize>()
    }
}

/// A symbolic callable can require a native provider ABI without a typed
/// body edge. This is also the constructor read in `CallableMetadata`.
pub fn builtin_callable_symbol(op: &crate::OpIR) -> Option<&str> {
    (op.kind == OpKind::BuiltinFunc)
        .then_some(op.s_value.as_deref())
        .flatten()
}

/// Compiler metadata creates executable identity edges without allocating a
/// second Python callable. Only the internal publisher consumes this JSON;
/// merely spelling one of these symbols in guest data creates no edge.
pub fn visit_gpu_descriptor_body_symbols(function: &FunctionIR, visit: impl FnMut(&str)) {
    collect_gpu_descriptor_body_symbols(function, visit).unwrap_or_else(|error| panic!("{error}"));
}

fn collect_gpu_descriptor_body_symbols(
    function: &FunctionIR,
    mut visit: impl FnMut(&str),
) -> Result<(), String> {
    if !function.ops.iter().any(|op| {
        op.kind == OpKind::Call && op.s_value.as_deref() == Some(GPU_DESCRIPTOR_PUBLISHER)
    }) {
        return Ok(());
    }
    let constants: BTreeMap<&str, &str> = function
        .ops
        .iter()
        .filter_map(|op| {
            (op.kind == OpKind::ConstStr).then_some(())?;
            Some((op.out.as_deref()?, op.s_value.as_deref()?))
        })
        .collect();
    for op in &function.ops {
        if op.kind != OpKind::Call || op.s_value.as_deref() != Some(GPU_DESCRIPTOR_PUBLISHER) {
            continue;
        }
        let payload = op
            .args
            .as_ref()
            .and_then(|args| args.get(1))
            .and_then(|name| constants.get(name.as_str()))
            .ok_or("GPU metadata publisher lost its constant descriptor")?;
        let descriptor: serde_json::Value = serde_json::from_str(payload)
            .map_err(|error| format!("invalid compiler GPU descriptor: {error}"))?;
        if let Some(bodies) = descriptor
            .get("python_bodies")
            .and_then(serde_json::Value::as_object)
        {
            for body in bodies.values() {
                let symbol = body
                    .get("symbol")
                    .and_then(serde_json::Value::as_str)
                    .ok_or("GPU body identity lacks its executable symbol")?;
                visit(symbol);
            }
        }
    }
    Ok(())
}
