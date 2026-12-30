//! Project import evidence from the same held revisions used for source discovery.
//! A miss asks for the admitted bytes. Package topology stays out of these facts.

use super::super::syntax_facts::{source_key, source_wave};
use super::*;
use molt_discovery::closed_world::scan::{self, ImportRequestKind, SourceAllExports};

impl From<scan::MetadataValue> for wire::ImportMetadata {
    fn from(value: scan::MetadataValue) -> Self {
        use wire::ImportMetadataKind as Kind;
        let (kind, value) = match value {
            scan::MetadataValue::Known(text) => (Kind::Known, Some(text)),
            scan::MetadataValue::None => (Kind::None, None),
            scan::MetadataValue::Unknown => (Kind::Unknown, None),
            scan::MetadataValue::Invalid => (Kind::Invalid, None),
        };
        Self { kind, value }
    }
}

impl From<scan::ImportPlan> for wire::ImportCandidates {
    fn from(plan: scan::ImportPlan) -> Self {
        Self {
            modules: plan.modules,
            errors: plan.errors.into_iter().map(|e| e.as_str().into()).collect(),
            requires_runtime: plan.requires_runtime,
            requires_runtime_execution: plan.requires_runtime_execution,
        }
    }
}

impl From<scan::ImportSite> for wire::InventorySite {
    fn from(site: scan::ImportSite) -> Self {
        Self {
            source: source_key(site.source),
            star_owners: site.star_owners().unwrap_or_default().to_vec(),
            request: site.request.map(|r| wire::ImportOperands {
                kind: match r.kind {
                    ImportRequestKind::Statement => wire::ImportOperation::Statement,
                    ImportRequestKind::ImportModule => wire::ImportOperation::ImportModule,
                    ImportRequestKind::DunderImport => wire::ImportOperation::DunderImport,
                },
                name: r.name,
                level: r.level,
                fromlist: r.fromlist,
                globals_were_supplied: !matches!(r.globals, scan::ImportGlobals::Omitted),
                globals_state: match r.globals {
                    scan::ImportGlobals::Captured(state) => Some(wire::CapturedImportGlobals {
                        package: state.package.map(Into::into),
                        spec_parent: state.spec_parent.map(Into::into),
                        name: state.name.map(Into::into),
                        has_path: state.has_path,
                    }),
                    _ => None,
                },
                package_argument: r.package_argument.map(Into::into),
                level_is_invalid: r.level_is_invalid,
            }),
            plan: site.plan.into(),
            owner_plan: site.owner_plan.into(),
            bindings: site
                .bindings
                .into_iter()
                .map(|(local, member)| wire::ImportAlias { local, member })
                .collect(),
        }
    }
}

impl From<molt_discovery::closed_world::program::IntrinsicEvidence> for wire::IntrinsicInventory {
    fn from(facts: molt_discovery::closed_world::program::IntrinsicEvidence) -> Self {
        Self {
            used: facts.used,
            unread: facts
                .unread
                .into_iter()
                .map(|(name, intrinsic, line, col)| wire::IntrinsicBinding {
                    name,
                    intrinsic,
                    line,
                    col,
                })
                .collect(),
            discarded: facts
                .discarded
                .into_iter()
                .map(|(intrinsic, line)| wire::DiscardedIntrinsic { intrinsic, line })
                .collect(),
            policy_gate: facts.policy_gate,
            generated_stub: facts.generated_stub,
            facade: facts
                .facade
                .map(|keys| keys.into_iter().map(source_key).collect()),
        }
    }
}

impl From<scan::ImportInventory> for wire::ImportInventory {
    fn from(inventory: scan::ImportInventory) -> Self {
        use wire::InventoryExportKind as Kind;
        let (exports, names, reason) = match inventory.exports {
            SourceAllExports::Absent => (Kind::Absent, vec![], None),
            SourceAllExports::Incomplete => (Kind::Incomplete, vec![], None),
            SourceAllExports::Known(names) => (
                Kind::Known,
                names.iter().map(ToString::to_string).collect(),
                None,
            ),
            SourceAllExports::Unknown(reason) => {
                (Kind::Unknown, vec![], Some(reason.as_str().into()))
            }
        };
        Self {
            intrinsics: None,
            sites: inventory.sites.into_iter().map(Into::into).collect(),
            exports,
            names,
            reason,
        }
    }
}

/// Activations include class and type-alias bodies as well as functions.
/// An absent coordinate is still a negative premise answer for this source.
fn activation_key(key: &wire::SourceKey) -> Option<SourceKey> {
    use molt_discovery::SourceKind;
    let kind = SourceKind::from_name(&key.kind)?;
    if !matches!(
        kind,
        SourceKind::FunctionDef
            | SourceKind::AsyncFunctionDef
            | SourceKind::ClassDef
            | SourceKind::TypeAlias
            | SourceKind::Lambda
            | SourceKind::GeneratorExp
    ) {
        return None;
    }
    Some(SourceKey {
        line: key.line,
        col: key.col,
        end_line: key.end_line,
        end_col: key.end_col,
        kind,
    })
}

/// Declaration witnesses do not activate a deferred region. Keep the first
/// breadth-first mention used by client diagnostics, even for dotted aliases.
fn absolute_imports(tree: &molt_discovery::Tree) -> Vec<wire::AbsoluteImport> {
    use molt_discovery::{Node, Tree};
    let mut declarations = Vec::new();
    for node in tree.walk(Tree::ROOT) {
        let (names, owner) = match tree.node(node) {
            Node::Import { names, .. } => (names, None),
            Node::ImportFrom {
                module: Some(owner),
                level: 0,
                names,
                ..
            } => (names, Some(owner)),
            _ => continue,
        };
        for &alias in names.iter() {
            let Node::Alias { name, .. } = tree.node(alias) else {
                unreachable!("expected import alias")
            };
            declarations.push(wire::AbsoluteImport {
                name: owner.map_or_else(|| name.to_string(), |base| format!("{base}.{name}")),
                line: tree.line(node),
            });
        }
    }
    declarations
}

enum InventoryInput {
    Missing,
    Refused(wire::SyntaxRefusal),
    Held(Arc<ProgramSource>, Arc<OwnerNamespace>),
}

impl OwnerSession {
    pub(in crate::backend_process) fn import_inventory(
        &mut self,
        request: &wire::ImportInventoryRequest,
    ) -> Result<wire::ImportInventoryResponse, String> {
        let target =
            TargetMinor::from_minor(request.target_minor).ok_or("unsupported inventory target")?;
        self.begin(request.operation);
        // Resolve path replacements and inline aliases in source order.
        // Each projection owns the exact generation visible at that row.
        let inputs = request
            .sources
            .iter()
            .map(|row| {
                self.inventory_input(target, &row.source)
                    .map(|input| (row, input))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let results = source_wave(self, &inputs, |(row, input)| {
            Self::inventory_for(request, target, row, input)
        })
        .into_iter()
        .collect::<Result<_, _>>()?;
        Ok(wire::ImportInventoryResponse {
            producer: super::super::SOURCE_PUBLICATION_PRODUCER.into(),
            results,
        })
    }

    fn inventory_input(
        &mut self,
        target: TargetMinor,
        input: &wire::SyntaxFactsSource,
    ) -> Result<InventoryInput, String> {
        if !is_sha256(&input.key)
            || (input.path.is_none() && input.text.is_none())
            || !input.support_roots.is_empty()
        {
            return Err("import inventory requires a complete keyed source".into());
        }
        if let Some(text) = &input.text
            && text_key(text) != input.key
        {
            return Err("inventory source text does not match its key".into());
        }
        use molt_discovery::closed_world::program::ProgramSourceRefusal;
        let revision =
            match self
                .revisions
                .acquire_with(SourceView::of(input, target), &input.key, || {
                    input.text.as_deref().map(std::borrow::Cow::Borrowed)
                }) {
                Ok(Some((revision, _))) => revision,
                Ok(None) => return Ok(InventoryInput::Missing),
                Err(error) => {
                    let refusal = match error {
                        ProgramSourceRefusal::Parse(e) => (&e).into(),
                        ProgramSourceRefusal::SymbolTable(e) => (&e).into(),
                        ProgramSourceRefusal::Codegen(e) => (&e).into(),
                        ProgramSourceRefusal::UnknownSupportRoots(_) => {
                            return Err("unexpected support roots in import inventory".into());
                        }
                    };
                    return Ok(InventoryInput::Refused(refusal));
                }
            };
        let namespace = revision.namespace(input.package.as_deref(), target);
        Ok(InventoryInput::Held(
            Arc::clone(&revision.source),
            namespace,
        ))
    }

    fn inventory_for(
        request: &wire::ImportInventoryRequest,
        target: TargetMinor,
        row: &wire::ImportInventorySource,
        admitted: &InventoryInput,
    ) -> Result<wire::ImportInventoryResult, String> {
        let result = |inventory, initialization, refusal| wire::ImportInventoryResult {
            key: row.source.key.clone(),
            module_name: row.module_name.clone(),
            inventory,
            initialization,
            refusal,
        };
        let (source, namespace) = match admitted {
            InventoryInput::Missing => return Ok(result(None, None, None)),
            InventoryInput::Refused(error) => return Ok(result(None, None, Some(error.clone()))),
            InventoryInput::Held(source, namespace) => (source, namespace),
        };
        let local;
        let premise = match &row.premise {
            Some(premise) => premise,
            None => {
                local = wire::ImportInventoryPremise {
                    foreign_writes: None,
                    foreign_universe: None,
                    noncanonical_imports: vec![],
                    member_writes: vec![0; 3],
                    entry_member_writes: vec![0; 3],
                    normal_none_intrinsics: vec![0; 4],
                    code_rebinding: false,
                    opaque_activation_sources: None,
                };
                &local
            }
        };
        let words = |items: &[String]| {
            items
                .iter()
                .map(|s| Box::<str>::from(s.as_str()))
                .collect::<Vec<_>>()
        };
        let callback = CallbackWritable::from_spelled_premise(
            &source.table().names,
            premise.foreign_writes.as_deref().map(words).as_deref(),
            premise.foreign_universe.as_deref().map(words).as_deref(),
            namespace.own_writes.as_deref(),
        )
        .with_initializer_writes(&source.table().names, &namespace.initializer_writes);
        let opaque = premise
            .opaque_activation_sources
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|key| activation_key(key).ok_or("unknown activation kind"))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        let members = |words: &[u64]| {
            words
                .try_into()
                .map(Bits::<3>)
                .map_err(|_| String::from("inventory needs three member mask words"))
        };
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &premise.noncanonical_imports,
            callback_member_writes: members(&premise.member_writes)?,
            entry_invalid_members: members(&premise.entry_member_writes)?,
            normal_none_intrinsics: normal_none_intrinsics(&premise.normal_none_intrinsics)?,
            foreign_writes_builtins: premise.foreign_writes.as_deref().is_some_and(|words| {
                words
                    .iter()
                    .any(|word| word == molt_discovery::module_names::MODULE_BUILTINS)
            }),
            target_minor: target.minor(),
            target_sys_platform: request.target_sys_platform.as_deref(),
            // Package custody models an actual import of this module, not
            // execution as a script. Later writes and callbacks still flow
            // through the normal module SSA before the name is used.
            entry: UnitEntry::Module {
                imported_as: matches!(request.query, wire::ImportInventoryQuery::Initialization(_))
                    .then_some(row.module_name.as_str()),
                origin: molt_discovery::closed_world::transfer::SourceOrigin::Program,
            },
            native_class_preparation: true,
            activation_arguments: &[],
            code_rebinding: if premise.code_rebinding {
                CodeRebinding::Possible {
                    opaque_activation_sources: opaque.as_deref(),
                }
            } else {
                CodeRebinding::Closed
            },
        };
        let context = ModuleContext {
            module_name: Some(&row.module_name),
            is_package: row.is_package,
        };
        let initialization = match &request.query {
            wire::ImportInventoryQuery::Initialization(initialization) => initialization,
            wire::ImportInventoryQuery::Intrinsics(settings) => {
                let mut inventory =
                    wire::ImportInventory::from(source.import_inventory(&context, &policy));
                inventory.intrinsics = Some(
                    source
                        .intrinsic_evidence(&settings.loaders, &settings.stub_marker)
                        .into(),
                );
                return Ok(result(Some(inventory), None, None));
            }
        };
        let files = source
            .initialization_import_inventory(&context, &policy)
            .into_initialization();
        let init = wire::InitializationImports {
            declarations: initialization
                .declarations
                .then(|| absolute_imports(source.tree())),
            immediate: files.immediate,
            deferred: files.deferred,
            statements: files.statements.into(),
            stars: files
                .stars
                .into_iter()
                .map(|star| wire::StarDemand {
                    owner: star.owner,
                    statement: star.statement,
                    deferred: star.deferred,
                })
                .collect(),
            star_children: files.star_children,
        };
        Ok(result(None, Some(init), None))
    }
}
