//! Admit the predicted texts, compile them and report every `eval` and `exec` call.

use super::{
    DiscoveredSources, DiscoveryStage, Input, OwnerSession, ProgramBinding, ProgramSourceRefusal,
    SourceAnalysis, SourceIdentity, TextId, hex_digest, wire,
};
use crate::backend_process::owner_scans;
use crate::backend_process::owner_scans::application_entries::CompiledTexts;
use crate::backend_process::owner_scans::source_bodies::refusal_kind;
use crate::backend_process::syntax_facts::{bind_declared_source, text_key};
use molt_backend::source_bodies::{
    TextBody, TextInput, TextRow, emit_text_table, lower_text, reserve_code_symbols,
};
use molt_discovery::closed_world::evaluated_text::{Miss, MissCause, TextMode};
use molt_discovery::closed_world::program::{DemandDiscovery, ModuleId, ProgramSyntax};
use molt_discovery::closed_world::program_texts::{ProgramTexts, TextSource};
use molt_discovery::{PythonString, TargetMinor};
use molt_ir::content_digest::bytes_to_lower_hex;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The texts that the program evaluates, and the calls that evaluate them.
#[derive(Default)]
pub(super) struct ProgramTextSources {
    predicted: ProgramTexts,
    pub(super) inputs: BTreeMap<TextId, Arc<Input>>,
    /// The source of each predicted text, or why it has none.
    admitted: BTreeMap<(TextMode, PythonString), Result<TextId, TextRefusal>>,
}

/// Why a predicted text has no body.
enum TextRefusal {
    /// The text holds a surrogate, so it has no UTF-8 form.
    Encoding,
    Source(ProgramSourceRefusal),
    Symbols,
    /// The lowering refused the body, with the line of the first cause.
    Body(wire::BodyRefusalKind, u32),
}

impl std::fmt::Display for TextRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encoding => write!(f, "the text holds a surrogate"),
            Self::Source(refusal) => write!(f, "{refusal:?}"),
            Self::Symbols => write!(f, "the text has no code symbols"),
            Self::Body(reason, line) => write!(f, "{reason:?} at line {line} of the text"),
        }
    }
}

impl DiscoveryStage<'_> {
    /// Give each text that `demand` predicts a source, and return the new
    /// ones. The caller solves again until no text is new.
    pub(super) fn admit_texts(
        &mut self,
        demand: &DemandDiscovery,
        target: TargetMinor,
    ) -> Result<Vec<ModuleId>, String> {
        let by_id: BTreeMap<ModuleId, Arc<Input>> = self
            .sources
            .values()
            .map(|source| &source.input)
            .chain(self.texts.inputs.values())
            .map(|input| (input.id, Arc::clone(input)))
            .collect();
        let mut predicted = std::mem::take(&mut self.texts.predicted);
        predicted.extend(demand, |id| {
            let input = &by_id[&id];
            TextSource {
                identity: input.identity.borrowed(),
                origin: self.origin(input),
                source: &input.source,
            }
        });
        self.texts.predicted = predicted;
        let texts = &mut self.texts;
        let mut fresh = Vec::new();
        for (&(module, _), row) in texts.predicted.sites() {
            for text in &row.texts {
                let key = (row.mode, text.clone());
                if texts.admitted.contains_key(&key) {
                    continue;
                }
                let admitted = Self::admit_text(
                    &mut self.next_slot,
                    (self.prior, &self.context),
                    target,
                    (row.mode, text),
                    &by_id[&module].analysis,
                )?;
                texts.admitted.insert(
                    key,
                    admitted.map(|(id, input)| {
                        fresh.push(input.id);
                        texts.inputs.insert(id, input);
                        id
                    }),
                );
            }
        }
        Ok(fresh)
    }

    fn admit_text(
        next_slot: &mut usize,
        (prior, context): (Option<&DiscoveredSources>, &str),
        target: TargetMinor,
        (mode, text): (TextMode, &PythonString),
        analysis: &SourceAnalysis,
    ) -> Result<Result<(TextId, Arc<Input>), TextRefusal>, String> {
        let Some(text) = text.as_utf8() else {
            return Ok(Err(TextRefusal::Encoding));
        };
        let key = text_key(text);
        let id = TextId {
            mode,
            digest: hex_digest(&key)?,
        };
        let prior = prior.and_then(|prior| prior.texts.inputs.get(&id));
        let (products, source) = match prior {
            Some(prior) => (Arc::clone(&prior.products), Arc::clone(&prior.source)),
            None => match ProgramSyntax::admit_text(text, mode, target)
                .and_then(|syntax| bind_declared_source(syntax, &[]))
            {
                Ok((source, declarations)) => (
                    owner_scans::SourceProducts::new(declarations),
                    Arc::new(source),
                ),
                Err(refusal) => return Ok(Err(TextRefusal::Source(refusal))),
            },
        };
        let slot = match prior {
            Some(prior) => prior.id,
            None => Self::allocate_slot(next_slot)?,
        };
        let input = OwnerSession::bind_program_input(
            ProgramBinding {
                identity: SourceIdentity::Text(id),
                resolver_context: Some(context),
                package: None,
                is_package: false,
                // The policy of the program. A text has no module context.
                analysis: SourceAnalysis {
                    context: None,
                    canonical_imports: analysis.canonical_imports,
                    native_class_preparation: analysis.native_class_preparation,
                    normal_none_intrinsics: analysis.normal_none_intrinsics,
                },
            },
            target,
            slot,
            &mut owner_scans::SourceRevision {
                products,
                digest: key,
                source,
                namespaces: Default::default(),
                file_execution: None,
            },
        );
        Ok(Ok((id, input)))
    }
}

fn lower(id: TextId, input: &Input) -> Result<TextBody, TextRefusal> {
    let symbol = format!(
        "pytext.{}.{}",
        id.mode.name(),
        bytes_to_lower_hex(&id.digest)
    );
    let refused = |refusal: molt_backend::source_bodies::ModuleInitializerRefusal| {
        TextRefusal::Body(refusal_kind(refusal.reason), refusal.line)
    };
    let symbols =
        reserve_code_symbols(&input.source, &format!("{symbol}.")).ok_or(TextRefusal::Symbols)?;
    let code_symbols = symbols
        .iter()
        .map(|(site, symbol)| (*site, symbol.as_str()))
        .collect();
    lower_text(
        &input.source,
        id.mode,
        TextInput {
            symbol: &symbol,
            code_symbols: &code_symbols,
            frame_locals_may_be_written: input.premise.frame_locals_writer.is_some(),
        },
    )
    .map_err(refused)
}

impl DiscoveredSources {
    /// `files` names the code of each compiled module. The number of table
    /// operations continues after the temporaries that `ops` defines.
    pub(in crate::backend_process::owner_scans) fn compile_texts(
        &self,
        files: &BTreeMap<String, String>,
        next: &mut usize,
    ) -> CompiledTexts {
        let mut compiled = CompiledTexts::default();
        let modules: BTreeMap<ModuleId, &Input> = super::inputs(&self.sources, &self.texts.inputs)
            .map(|input| (input.id, input))
            .collect();
        let mut bodies = Vec::new();
        let mut indices = BTreeMap::new();
        for (id, input) in &self.texts.inputs {
            indices.insert(
                *id,
                lower(*id, input).map(|body| {
                    bodies.push(body);
                    bodies.len() - 1
                }),
            );
        }
        let mut rows = Vec::new();
        for (&(module, site), texts) in self.texts.predicted.sites() {
            // A text gives no texts, so its rows never look for its file.
            let name = modules[&module].name();
            let mut misses: Vec<String> = texts.misses.iter().map(|miss| self.miss(miss)).collect();
            let mut compiled_texts = Vec::new();
            for text in &texts.texts {
                let key = (texts.mode, text.clone());
                let body = self.texts.admitted[&key]
                    .as_ref()
                    .and_then(|id| indices[id].as_ref());
                match (body, files.get(name)) {
                    (Ok(&body), Some(file)) => {
                        compiled_texts.push(text);
                        rows.push(TextRow {
                            file,
                            site,
                            mode: texts.mode,
                            text,
                            body,
                        });
                    }
                    (Ok(_), None) => misses.push("the module has no compiled code".to_owned()),
                    (Err(refusal), _) => misses.push(format!("text refused: {refusal}")),
                }
            }
            if compiled_texts.is_empty() && misses.is_empty() {
                misses.push(format!("{:?}", MissCause::NoCall));
            }
            let mut line = format!(
                "{name}:{} {}(): {} compiled text(s)",
                site.line,
                texts.mode.name(),
                compiled_texts.len()
            );
            for text in compiled_texts {
                let text = text.as_utf8().expect("a compiled text has a UTF-8 form");
                line.push_str(&format!("; {text:?}"));
            }
            for miss in misses {
                line.push_str("; ");
                line.push_str(&miss);
            }
            compiled.report.push(line);
        }
        if let Some(input) = self.texts.inputs.values().next() {
            emit_text_table(&input.source, &bodies, &rows, next, &mut compiled.table);
        }
        if !rows.is_empty() {
            compiled.functions = bodies.into_iter().flat_map(|body| body.functions).collect();
        }
        compiled
    }

    fn miss(&self, &(module, Miss { span, cause }): &(ModuleId, Miss)) -> String {
        let name = super::inputs(&self.sources, &self.texts.inputs)
            .find(|input| input.id == module)
            .map_or("<string>", Input::name);
        format!("{cause:?} at {name}:{}", span.line)
    }
}
