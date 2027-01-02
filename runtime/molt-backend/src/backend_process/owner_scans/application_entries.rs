//! Synthetic application entries share the ordinary addressed-body publisher.

use super::{initializers, wire};
use molt_discovery::TargetMinor;
use molt_ir::addressed_program::AddressedProgram;
use molt_ir::ir::{BackendIrDocument, CodeTemperature, FunctionReturnAbi, SimpleIR};
use molt_ir::native_callable_abi::NativeCallableAbi;
use molt_ir::tir::op_routing::NativeCallableBinding;
use molt_ir::{FunctionIR, OpIR, OpKind};
use std::collections::BTreeSet;
use std::path::Path;

fn function(name: &str, abi: FunctionReturnAbi, ops: Vec<OpIR>) -> FunctionIR {
    FunctionIR {
        name: name.to_owned(),
        return_abi: abi,
        ops,
        ..FunctionIR::default()
    }
}

/// An entry that one interpreter runs once: the start of the program and the
/// construction of its image.
fn once(name: &str, abi: FunctionReturnAbi, ops: Vec<OpIR>) -> FunctionIR {
    FunctionIR {
        code_temperature: CodeTemperature::Cold,
        ..function(name, abi, ops)
    }
}

fn operands(kind: OpKind, args: &[&str], out: Option<&str>) -> OpIR {
    let mut op = OpIR::new(kind);
    op.args = Some(args.iter().map(|argument| (*argument).to_owned()).collect());
    op.out = out.map(str::to_owned);
    op
}

fn value(kind: OpKind, literal: i64, out: Option<&str>) -> OpIR {
    let mut op = OpIR::new(kind);
    op.value = Some(literal);
    op.out = out.map(str::to_owned);
    op
}

fn text(literal: &str, out: &str) -> OpIR {
    let mut op = OpIR::new(OpKind::ConstStr);
    op.s_value = Some(literal.to_owned());
    op.out = Some(out.to_owned());
    op
}

fn call(symbol: &str, args: &[&str], out: &str) -> OpIR {
    let mut op = operands(OpKind::Call, args, Some(out));
    op.s_value = Some(symbol.to_owned());
    op
}

fn none(out: &str) -> OpIR {
    let mut op = OpIR::new(OpKind::ConstNone);
    op.out = Some(out.to_owned());
    op
}

/// Runtime setup stops at its first pending error. CFG markers and explicit
/// checks are already accounted for by the generated operation authority.
fn guard(ops: Vec<OpIR>, check_at_entry: bool) -> Vec<OpIR> {
    let mut guarded = Vec::with_capacity(2 * ops.len() + 3);
    let check = || value(OpKind::CheckException, 1, None);
    if check_at_entry {
        guarded.push(check());
    }
    for op in ops {
        let needs_check = !op.kind.is_exception_check() && !op.kind.is_structural();
        guarded.push(op);
        if needs_check {
            guarded.push(check());
        }
    }
    guarded.push(value(OpKind::Label, 1, None));
    let mut unwind = OpIR::new(OpKind::RetVoid);
    unwind.unwind = true;
    guarded.push(unwind);
    guarded
}

const ISOLATE_BOOTSTRAP: &str = "molt_isolate_bootstrap";

fn prefix(input: &wire::ProgramApplicationEntries, minor: TargetMinor, slots: i64) -> Vec<OpIR> {
    let mut ops = vec![value(OpKind::CodeSlotsInit, slots, None)];
    for (number, raw, boxed) in [
        (3, "v3_raw", "v3"),
        (i64::from(minor.minor()), "v4_raw", "v4"),
        (i64::from(input.version_micro), "v5_raw", "v5"),
    ] {
        ops.push(value(OpKind::Const, number, Some(raw)));
        ops.push(operands(OpKind::Box, &[raw], Some(boxed)));
    }
    ops.push(text(&input.version_release, "v6"));
    ops.push(value(
        OpKind::Const,
        i64::from(input.version_serial),
        Some("v7_raw"),
    ));
    ops.push(operands(OpKind::Box, &["v7_raw"], Some("v7")));
    ops.push(call(
        "molt_sys_set_version_info",
        &["v3", "v4", "v5", "v6", "v7"],
        "v8",
    ));
    ops
}

fn dispatcher(mut ops: Vec<OpIR>, modules: &[wire::ProgramApplicationImport]) -> FunctionIR {
    let mut next = 9;
    let mut temp = || {
        let name = format!("v{next}");
        next += 1;
        name
    };
    let module = temp();
    let missing = temp();
    let unloaded = temp();
    ops.extend([
        operands(OpKind::ModuleCacheGet, &["p0"], Some(&module)),
        none(&missing),
        operands(OpKind::Is, &[&module, &missing], Some(&unloaded)),
        operands(OpKind::If, &[&unloaded], None),
    ]);
    for (index, row) in modules.iter().enumerate() {
        let expected = temp();
        let matches = temp();
        let initialized = temp();
        ops.extend([
            text(&row.module, &expected),
            operands(OpKind::StringEq, &["p0", &expected], Some(&matches)),
            operands(OpKind::If, &[&matches], None),
            call(&row.symbol, &[], &initialized),
        ]);
        if index + 1 < modules.len() {
            ops.push(OpIR::new(OpKind::Else));
        }
    }
    ops.extend((0..=modules.len()).map(|_| OpIR::new(OpKind::EndIf)));
    let loaded = temp();
    ops.extend([
        operands(OpKind::ModuleCacheGet, &["p0"], Some(&loaded)),
        operands(OpKind::Ret, &[&loaded], None),
    ]);
    FunctionIR {
        params: vec!["p0".to_owned()],
        param_types: Some(vec!["i64".to_owned()]),
        ..function(
            "molt_isolate_import",
            FunctionReturnAbi::Value,
            guard(ops, false),
        )
    }
}

/// Resolve only calls made by these wrappers. Emit the same symbolic slot
/// operands used elsewhere; the final document still owns the registry IDs.
fn bind_registry(mut ops: Vec<OpIR>, rows: &[wire::ProgramApplicationImport]) -> Vec<OpIR> {
    if rows.is_empty() {
        return ops;
    }
    let mut next = 1 + ops
        .iter()
        .filter_map(|op| op.out.as_deref()?.strip_prefix('v')?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    let mut bound = Vec::with_capacity(ops.len() + 2 * rows.len());
    for mut op in ops.drain(..) {
        if op.kind == OpKind::Call
            && let Some(row) = rows
                .iter()
                .find(|row| Some(row.symbol.as_str()) == op.s_value.as_deref())
        {
            let slot = format!("v{next}");
            let boxed = format!("v{}", next + 1);
            next += 2;
            let mut read = OpIR::new(OpKind::ModuleSlot);
            read.s_value = Some(row.module.clone());
            read.out = Some(slot.clone());
            bound.push(read);
            bound.push(operands(OpKind::Box, &[&slot], Some(&boxed)));
            op.args = Some(vec![boxed]);
            op.s_value = Some(
                molt_ir::runtime_fn_generated::RuntimeFn::ModuleEnsure
                    .symbol()
                    .to_owned(),
            );
        }
        bound.push(op);
    }
    bound
}

/// The bodies of the texts, the operations that publish them and one report
/// line for each call.
#[derive(Default)]
pub(super) struct CompiledTexts {
    pub functions: Vec<FunctionIR>,
    pub table: Vec<OpIR>,
    pub report: Vec<String>,
}

/// The slots that some operations fill. Copies of a `finally` suite fill the
/// slot of one definition more than once.
fn code_slots<'a>(ops: impl Iterator<Item = &'a OpIR>) -> usize {
    ops.filter(|op| op.kind == OpKind::CodeSlotSet)
        .filter_map(|op| op.s_value.as_deref())
        .collect::<BTreeSet<_>>()
        .len()
}

/// The image already numbered every definition. A wire request reports
/// only the slots it owns, before the compiler adds its text bodies.
pub(super) enum EntrySlots<'a> {
    Complete,
    AddText(&'a [FunctionIR]),
}

/// The package of a module that the program runs by name. `runpy` imports it
/// before the first statement of that module.
#[derive(Clone, Copy)]
pub(super) enum EntryPackage<'a> {
    /// A registry row with an initializer. The row starts its own parents.
    Source(&'a str),
    /// A namespace has no initializer. The import system makes the module.
    Namespace(&'a str),
}

impl EntryPackage<'_> {
    fn import(self) -> Vec<OpIR> {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        const NAME: &str = "package";
        const MODULE: &str = "package_module";
        match self {
            Self::Source(name) => {
                const SLOT: &str = "package_slot";
                let mut slot = OpIR::new(OpKind::ModuleSlot);
                slot.s_value = Some(name.to_owned());
                slot.out = Some(SLOT.to_owned());
                vec![
                    slot,
                    operands(OpKind::Box, &[SLOT], Some(NAME)),
                    call(RuntimeFn::ModuleEnsure.symbol(), &[NAME], MODULE),
                ]
            }
            Self::Namespace(name) => vec![
                text(name, NAME),
                call(RuntimeFn::ModuleImport.symbol(), &[NAME], MODULE),
            ],
        }
    }
}

/// The body that the registry row of a C module names. The runtime gives it a
/// spec to make the module, or a made module to execute. It passes both to the
/// transaction that runs `init` of the C object.
pub(super) fn c_module(symbol: &str, module: &str, init: &str) -> FunctionIR {
    let invoke = operands(OpKind::InvokeFfi, &["v0", "p0", "p1"], Some("v1")).with_cold(|cold| {
        cold.native_callable_export = Some(module.to_owned());
        cold.native_callable_binding = Some(NativeCallableBinding::DirectSymbol);
        cold.native_callable_abi = Some(NativeCallableAbi::PyinitModuleV1);
        cold.native_callable_symbol = Some(init.to_owned());
    });
    let ops = vec![
        text(module, "v0"),
        invoke,
        operands(OpKind::Ret, &["v1"], None),
    ];
    FunctionIR {
        module: Some(module.to_owned()),
        params: vec!["p0".to_owned(), "p1".to_owned()],
        ..function(symbol, FunctionReturnAbi::Value, guard(ops, false))
    }
}

pub(super) fn build(
    input: &wire::ProgramApplicationEntries,
    minor: TargetMinor,
    constants: Vec<OpIR>,
    source_slots: EntrySlots<'_>,
    package: Option<EntryPackage<'_>>,
) -> Result<Vec<FunctionIR>, String> {
    let slots =
        i64::try_from(input.code_slots).map_err(|_| "invalid application code-slot count")?;
    let store = Path::new(&input.store);
    let mut bindings = BTreeSet::new();
    if !store.is_absolute()
        || input.source_imports.is_some() && !input.registry_imports.is_empty()
        || input.registry_imports.iter().any(|row| {
            row.module.is_empty()
                || !bindings.insert(row.symbol.as_str())
                || ![
                    Some(input.entry_symbol.as_str()),
                    input.sys_initializer.as_deref(),
                    input.spawn_initializer.as_deref(),
                ]
                .contains(&Some(row.symbol.as_str()))
        })
        || input.entry_symbol.is_empty()
        || input.trampoline_target.as_ref().is_some_and(|target| {
            input.source_imports.is_none() || target.is_empty() || *target == input.entry_symbol
        })
        || input.sys_initializer.as_ref().is_some_and(String::is_empty)
        || input
            .spawn_initializer
            .as_ref()
            .is_some_and(String::is_empty)
        || input.source_imports.as_ref().is_some_and(|rows| {
            let mut names = BTreeSet::new();
            rows.iter().any(|row| {
                row.module.is_empty() || row.symbol.is_empty() || !names.insert(&row.module)
            })
        })
    {
        return Err("invalid synthetic application entry inputs".into());
    }
    let mut functions = Vec::with_capacity(5);
    if let Some(target) = &input.trampoline_target {
        functions.push(FunctionIR {
            module: Some("__main__".to_owned()),
            ..once(
                &input.entry_symbol,
                FunctionReturnAbi::Void,
                vec![call(target, &[], "v0"), OpIR::new(OpKind::RetVoid)],
            )
        });
    }
    let slots = match source_slots {
        EntrySlots::Complete => slots,
        EntrySlots::AddText(bodies) => {
            let ops = bodies.iter().flat_map(|body| &body.ops).chain(&constants);
            i64::try_from(code_slots(ops))
                .ok()
                .and_then(|texts| slots.checked_add(texts))
                .ok_or("too many code slots")?
        }
    };
    let bootstrap = prefix(input, minor, slots);
    // Materialize the image once per interpreter. Keep the large object
    // construction stream in the bootstrap shared by every entry.
    let mut attached = if constants.is_empty() {
        bootstrap.clone()
    } else {
        vec![call(ISOLATE_BOOTSTRAP, &[], "v0")]
    };
    if let Some(symbol) = &input.sys_initializer {
        attached.push(call(symbol, &[], "v9"));
    }
    attached.extend(package.into_iter().flat_map(EntryPackage::import));
    let mut host = attached.clone();
    host.extend([
        call(&input.entry_symbol, &[], "v1"),
        OpIR::new(OpKind::RetVoid),
    ]);
    functions.push(once(
        "molt_host_init",
        FunctionReturnAbi::Void,
        bind_registry(guard(host, true), &input.registry_imports),
    ));
    if let Some(symbol) = &input.spawn_initializer {
        let mut next = if input.sys_initializer.is_some() {
            10
        } else {
            9
        };
        let mut temp = || {
            let name = format!("v{next}");
            next += 1;
            name
        };
        let spawning = temp();
        let mut check = call("molt_startup_entry_is_spawn", &[], &spawning);
        check.type_hint = Some("bool".to_owned());
        attached.extend([
            check,
            operands(OpKind::If, &[&spawning], None),
            call(symbol, &[], &temp()),
            OpIR::new(OpKind::Else),
            call(&input.entry_symbol, &[], &temp()),
            OpIR::new(OpKind::EndIf),
        ]);
    } else {
        attached.push(call(&input.entry_symbol, &[], "v1"));
    }
    attached.push(OpIR::new(OpKind::RetVoid));
    functions.push(once(
        "molt_main",
        FunctionReturnAbi::Void,
        bind_registry(guard(attached, true), &input.registry_imports),
    ));
    let mut isolate = bootstrap.clone();
    isolate.extend(constants);
    isolate.extend([none("v9"), operands(OpKind::Ret, &["v9"], None)]);
    functions.push(once(
        ISOLATE_BOOTSTRAP,
        FunctionReturnAbi::Value,
        guard(isolate, false),
    ));
    if let Some(rows) = &input.source_imports {
        functions.push(dispatcher(bootstrap, rows));
    }
    Ok(functions)
}

/// The entry bodies and the bodies of the texts.
type PublishedEntries = (
    Option<Vec<wire::ProgramInitializerBody>>,
    Option<wire::ProgramTexts>,
);

impl super::OwnerSession {
    pub(super) fn publish_application_entries(
        &mut self,
        input: Option<&wire::ProgramApplicationEntries>,
        minor: TargetMinor,
    ) -> Result<PublishedEntries, String> {
        let Some(input) = input else {
            return Ok((None, None));
        };
        if input.hold_for_link && !cfg!(feature = "native-backend") {
            return Err("this compiler cannot hold application entries for linking".into());
        }
        let (constants, texts) = self.source_constants();
        let mut functions = build(
            input,
            minor,
            constants,
            EntrySlots::AddText(&texts.functions),
            None,
        )?;
        let entries = functions.len();
        functions.extend(texts.functions);
        let document = BackendIrDocument {
            ir: SimpleIR {
                functions,
                profile: None,
            },
            module_registry: None,
            code_slots: Default::default(),
        };
        let (program, mut bodies) = AddressedProgram::from_compiler_document_projected(
            document,
            |function, header, digest, _| {
                initializers::project_body(
                    function,
                    digest,
                    None,
                    input.hold_for_link.then_some(header),
                )
            },
        )?;
        if input.hold_for_link
            && program
                .digests()
                .iter()
                .any(|digest| self.initializer_owners.contains_key(digest))
        {
            return Err("a source initializer owns a synthetic application body".into());
        }
        let store = Path::new(&input.store);
        for (digest, body) in program.digests().iter().zip(&mut bodies) {
            body.wire_size = Some(initializers::publish_body(
                store,
                *digest,
                &program.encode_compiler_body(digest)?,
            )?);
        }
        self.held_application = input.hold_for_link.then_some(program);
        // The daemon's log keeps the report without a request for diagnostics.
        // The Python driver keeps a copy only when they are on.
        for row in &texts.report {
            eprintln!("MOLT_BACKEND: text {row}");
        }
        let texts = wire::ProgramTexts {
            bodies: bodies.split_off(entries),
            report: texts.report,
        };
        Ok((Some(bodies), Some(texts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Baseline {
        minor: u8,
        request: wire::ProgramApplicationEntries,
        functions: Vec<FunctionIR>,
    }

    fn baselines() -> std::collections::BTreeMap<String, Baseline> {
        let mut captured: std::collections::BTreeMap<String, Baseline> = serde_json::from_str(
            include_str!("../../../../../tests/fixtures/synthetic_application_entries.json"),
        )
        .expect("captured Python application entries");
        // The capture has no temperatures, so this states them from its own
        // data: an entry without parameters starts the program or its image,
        // once, and one with a parameter serves requests. `build` never reads
        // the parameters; it marks an entry where it makes it.
        for function in captured.values_mut().flat_map(|row| &mut row.functions) {
            if function.params.is_empty() {
                function.code_temperature = CodeTemperature::Cold;
            }
        }
        captured
    }

    #[test]
    fn each_application_entry_matches_the_previous_operation_stream() {
        for (name, baseline) in baselines() {
            let minor = TargetMinor::from_minor(baseline.minor).unwrap();
            let actual = build(
                &baseline.request,
                minor,
                Vec::new(),
                EntrySlots::Complete,
                None,
            )
            .unwrap();
            assert_eq!(
                rmp_serde::to_vec_named(&actual).unwrap(),
                rmp_serde::to_vec_named(&baseline.functions).unwrap(),
                "{name}",
            );
            for function in &actual {
                molt_ir::ir::validate_function_transport_execution(function).unwrap();
            }
        }
    }

    #[test]
    #[cfg(feature = "native-backend")]
    fn changed_application_withdraws_old_bodies_from_the_resident_owner() {
        let mut baseline = baselines().remove("named_full_spawn").unwrap();
        let minor = TargetMinor::from_minor(baseline.minor).unwrap();
        baseline.request.store = std::env::temp_dir().to_str().unwrap().to_owned();
        baseline.request.hold_for_link = true;
        let mut session = super::super::OwnerSession::default();
        let old = session
            .publish_application_entries(Some(&baseline.request), minor)
            .unwrap()
            .0
            .unwrap();
        for (published, mut original) in old.iter().zip(baseline.functions) {
            let (pairs, remainder) = published.assembly.as_bytes().as_chunks::<2>();
            assert!(remainder.is_empty());
            let encoded: Vec<_> = pairs
                .iter()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect();
            let (_, header): (serde::de::IgnoredAny, serde_json::Value) =
                rmp_serde::from_slice(&encoded).unwrap();
            original.ops.clear();
            assert_eq!(header, serde_json::to_value(original).unwrap());
        }
        let digest = |body: &wire::ProgramInitializerBody| {
            molt_ir::addressed_program::FunctionDigest::parse_concatenated_hex(&body.digest)
                .unwrap()[0]
        };
        assert!(
            old.iter()
                .all(|body| session.holds_initializer(&digest(body)))
        );
        baseline.request.code_slots += 1;
        let current = session
            .publish_application_entries(Some(&baseline.request), minor)
            .unwrap()
            .0
            .unwrap();
        assert!(
            old.iter()
                .all(|body| !session.holds_initializer(&digest(body)))
        );
        assert!(session.take_initializers([digest(&old[0])]).is_err());
        let current: Vec<_> = current.iter().map(digest).collect();
        let owned = session.take_initializers(current.iter().copied()).unwrap();
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].digests(), current);
    }

    #[test]
    fn text_slots_extend_partial_counts_once_and_refuse_overflow() {
        let mut request = baselines().remove("named_full_spawn").unwrap().request;
        let minor = TargetMinor::from_minor(14).unwrap();
        let set = |symbol: &str| {
            let mut op = OpIR::new(OpKind::CodeSlotSet);
            op.s_value = Some(symbol.into());
            op
        };
        // Two exits of one `finally` suite install the same code.
        let text = FunctionIR {
            ops: vec![set("inner"), set("inner")],
            ..Default::default()
        };
        let slots = |request: &wire::ProgramApplicationEntries, mode| {
            build(request, minor, vec![set("text")], mode, None).map(|functions| {
                functions
                    .into_iter()
                    .flat_map(|f| f.ops)
                    .find(|op| op.kind == OpKind::CodeSlotsInit)
                    .unwrap()
                    .value
                    .unwrap()
            })
        };
        request.code_slots = 7;
        let texts = [text];
        assert_eq!(slots(&request, EntrySlots::Complete).unwrap(), 7);
        assert_eq!(slots(&request, EntrySlots::AddText(&texts)).unwrap(), 9);
        request.code_slots = i64::MAX as u64;
        assert_eq!(
            slots(&request, EntrySlots::AddText(&texts)).unwrap_err(),
            "too many code slots"
        );
    }

    #[test]
    fn mismatched_registry_and_source_dispatch_cannot_be_published() {
        let mut cases = baselines();
        let mut source = cases.remove("source_named").unwrap().request;
        source.registry_imports = cases.remove("script").unwrap().request.registry_imports;
        assert!(
            build(
                &source,
                TargetMinor::from_minor(13).unwrap(),
                Vec::new(),
                EntrySlots::Complete,
                None,
            )
            .is_err()
        );
        let mut compiled = cases.remove("named_full_spawn").unwrap().request;
        compiled.registry_imports[0].symbol = "different_provider".into();
        assert!(
            build(
                &compiled,
                TargetMinor::from_minor(14).unwrap(),
                Vec::new(),
                EntrySlots::Complete,
                None,
            )
            .is_err()
        );
    }
}
