//! Wire projections of admitted source units. Repeated source keys have one
//! dictionary slot for each independently reusable owner.

use molt_discovery::SourceKey;
use molt_discovery::closed_world::program::OwnerTransferKind;
use molt_discovery::closed_world::scan::{ImportPlan, SourceAllExports, UnitScan};
use molt_discovery::closed_world::transfer::Selector;
use molt_discovery::string_set::StringSet;
use molt_ir::deterministic_hash::HashMap;

use super::super::protocol::schema_generated as wire;
use super::super::syntax_facts::source_key;

#[derive(Default)]
pub(super) struct SourceKeys {
    ids: HashMap<SourceKey, u32>,
    pub(super) keys: Vec<wire::SourceKey>,
}

impl SourceKeys {
    fn id(&mut self, key: SourceKey) -> u32 {
        *self.ids.entry(key).or_insert_with(|| {
            let id =
                u32::try_from(self.keys.len()).expect("one batch has fewer than 2**32 source keys");
            self.keys.push(source_key(key));
            id
        })
    }

    fn many(&mut self, keys: &[SourceKey]) -> Vec<u32> {
        keys.iter().map(|&key| self.id(key)).collect()
    }

    pub(super) fn transfer(
        &mut self,
        scan: &UnitScan,
        kind: OwnerTransferKind,
    ) -> Option<wire::OwnerTransfer> {
        // The full scanner owns import/cache operations and their runtime
        // semantics. Entries with any such evidence must carry those rows.
        if scan.reads_import_cache
            || scan.uses_runtime_import_protocol
            || !scan.imports.is_empty()
            || !scan.star_modules.is_empty()
            || !scan.sites.is_empty()
            || !scan.bindings.is_empty()
            || (kind == OwnerTransferKind::CallFree
                && (!scan.calls.is_empty() || !scan.call_imports.is_empty()))
        {
            return None;
        }
        let opaque = |plan: &ImportPlan| {
            plan.modules.is_empty()
                && plan.errors.is_empty()
                && plan.requires_runtime
                && plan.requires_runtime_execution
        };
        let mut runtime_calls = Vec::with_capacity(scan.call_imports.len());
        for row in &scan.call_imports {
            let site = &row.site;
            if site.request.is_some()
                || !site.bindings.is_empty()
                || !opaque(&site.plan)
                || !opaque(&site.owner_plan)
            {
                return None;
            }
            runtime_calls.push(wire::OwnerRuntimeCall {
                identities: row.identities.0.to_vec(),
                site: self.id(site.source),
                returned_modules: row.returned_modules.clone(),
                returned_sources: self.many(&row.returned_sources),
                returned_exposed: self.many(&row.returned_exposed),
            });
        }
        let mut calls = Vec::with_capacity(scan.calls.len());
        for row in &scan.calls {
            let mut arguments = Vec::with_capacity(row.arguments.len());
            for (selector, direct, exposed) in &row.arguments {
                let (position, keyword) = match selector {
                    None => (None, None),
                    Some(Selector::Position(i)) => (Some(u32::try_from(*i).ok()?), None),
                    Some(Selector::Keyword(name)) => (None, Some(name.to_string())),
                };
                arguments.push(wire::OwnerCallOperand {
                    position,
                    keyword,
                    direct: self.many(direct),
                    exposed: self.many(exposed),
                });
            }
            let strings = |items: &[Box<str>]| items.iter().map(ToString::to_string).collect();
            calls.push(wire::OwnerCall {
                owner: self.id(row.owner),
                callees: self.many(&row.callees),
                intrinsic_result: row.intrinsic_result.0.to_vec(),
                arguments,
                argument_strings: row
                    .argument_strings
                    .iter()
                    .map(|value| value.as_deref().map(str::to_owned))
                    .collect(),
                bound_update_keys: row.bound_update_keys.as_deref().map(strings),
                unbound_update_keys: row.unbound_update_keys.as_deref().map(strings),
                dispatch: row.dispatch.as_str().into(),
                frame: row.frame.map(|key| self.id(key)),
            });
        }
        let declarations = scan
            .declarations
            .iter()
            .map(|row| wire::OwnerDeclaration {
                owner: self.id(row.owner),
                kind: row.kind.as_str().into(),
                positional: self.many(&row.positional),
                vararg: row.vararg.map(|key| self.id(key)),
                keywords: row
                    .keywords
                    .iter()
                    .map(|(name, key)| wire::OwnerKeyword {
                        name: name.to_owned(),
                        key: self.id(*key),
                    })
                    .collect(),
                kwarg: row.kwarg.map(|key| self.id(key)),
                required: self.many(&row.required),
            })
            .collect();
        let result = scan.function.as_ref().map(|row| wire::OwnerResult {
            owner: self.id(row.owner),
            returned: self.many(&row.returned),
            returned_exposed: self.many(&row.returned_exposed),
            yielded: self.many(&row.yielded),
            yielded_exposed: self.many(&row.yielded_exposed),
            returns_calls_only: row.returns_calls_only,
        });
        let attributes = scan
            .attributes
            .iter()
            .map(|row| wire::OwnerAttribute {
                owner: self.id(row.source),
                name: row.name.to_string(),
                receivers: self.many(&row.receivers),
            })
            .collect();
        let elements = scan
            .elements
            .iter()
            .map(|row| wire::OwnerElement {
                owner: self.id(row.source),
                protocol: row.protocol.name().into(),
                origins: self.many(&row.origins),
                key: row
                    .key
                    .as_ref()
                    .and_then(StringSet::exact_name)
                    .map(str::to_owned),
            })
            .collect();
        let callables = scan
            .callables
            .iter()
            .map(|(site, mask)| wire::OwnerCallable {
                owner: self.id(*site),
                identity_words: mask.0.to_vec(),
            })
            .collect();
        let completions = scan
            .completions
            .iter()
            .map(|(site, origins)| wire::OwnerCompletion {
                owner: self.id(*site),
                origins: self.many(origins),
            })
            .collect();
        let attribute_writes = scan
            .attribute_writes
            .iter()
            .map(|row| wire::OwnerWrite {
                source: self.id(row.source),
                owner: row.owner.map(|key| self.id(key)),
                receivers: self.many(&row.receivers),
                names: row
                    .names
                    .as_ref()
                    .map(|names| names.iter().map(ToString::to_string).collect()),
            })
            .collect();
        let partitions = scan
            .partitions
            .iter()
            .map(|(site, classes)| wire::OwnerPartition {
                owner: self.id(*site),
                classes: classes
                    .iter()
                    .map(|slot| wire::OwnerLiteralClass {
                        strings: slot
                            .as_ref()
                            .map(|strings| strings.iter().map(ToString::to_string).collect()),
                    })
                    .collect(),
            })
            .collect();
        let demands = scan
            .demands
            .iter()
            .map(|row| wire::OwnerDemand {
                source: self.id(row.source),
                phase: row.phase.name().into(),
                argument_count: row.argument_count,
                owner: row.owner.map(|key| self.id(key)),
                argument_call: row.argument_call.map(|key| self.id(key)),
            })
            .collect();
        let (status, names, reason): (_, &[Box<str>], _) = match &scan.all_exports {
            SourceAllExports::Absent => ("absent", &[], None),
            SourceAllExports::Known(names) => ("known", names, None),
            SourceAllExports::Unknown(reason) => ("unknown", &[], Some(reason.as_str())),
            SourceAllExports::Incomplete => {
                ("incomplete", &[], Some("export source is not a module"))
            }
        };
        let exports = wire::OwnerExport {
            status: status.into(),
            names: names.iter().map(ToString::to_string).collect(),
            reason: reason.map(str::to_owned),
        };
        Some(wire::OwnerTransfer {
            calls,
            runtime_calls,
            declarations,
            result,
            attributes,
            elements,
            callables,
            completions,
            attribute_writes,
            partitions,
            demands,
            exports,
        })
    }
}
