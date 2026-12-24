//! Compile the admitted texts and report every `eval` and `exec` call.

use super::{DiscoveredSources, Input, TextId, TextRefusal};
use crate::backend_process::owner_scans::application_entries::CompiledTexts;
use crate::backend_process::owner_scans::source_bodies::refusal_kind;
use molt_backend::source_bodies::{
    TextBody, TextInput, TextRow, emit_text_table, lower_text, reserve_code_symbols,
};
use molt_discovery::closed_world::evaluated_text::{Miss, MissCause};
use molt_discovery::closed_world::program::ModuleId;
use molt_ir::content_digest::bytes_to_lower_hex;
use std::collections::BTreeMap;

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
