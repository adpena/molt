use std::collections::BTreeSet;

use crate::backend_process::input::content::AddressedInputIdentity;
use crate::backend_process::protocol::DaemonJobTarget;
use crate::backend_process::protocol::schema_generated::{LinkPrepareRequest, LinkPrepareResponse};

pub(crate) struct PreparedLink {
    generation: u64,
    target_triple: Option<String>,
    pub(crate) document: Box<molt_backend::BackendIrDocument>,
    pub(crate) input: AddressedInputIdentity,
}

/// One admitted generation per connection, released with the connection.
#[derive(Default)]
pub(crate) struct PreparedLinkSession {
    next_generation: u64,
    held: Option<PreparedLink>,
}

impl PreparedLinkSession {
    pub(crate) fn prepare(
        &mut self,
        request: &LinkPrepareRequest,
        document: Box<molt_backend::BackendIrDocument>,
        input: AddressedInputIdentity,
    ) -> Result<LinkPrepareResponse, String> {
        let modules: BTreeSet<_> = request.stdlib_modules.iter().cloned().collect();
        let roots: BTreeSet<_> = request.stdlib_roots.iter().cloned().collect();
        let projection = molt_backend::passes::project_link_requirements(
            &document,
            &request.compiled_symbol_prefixes,
            (!modules.is_empty()).then_some(molt_backend::passes::StdlibProjectionRoots {
                entry_module: &request.entry_module,
                modules: &modules,
                symbols: &roots,
            }),
        );
        let mut response = LinkPrepareResponse {
            generation: None,
            missing_functions: Vec::new(),
            runtime_symbols: projection.runtime_symbols.into_iter().collect(),
            compiled_call_issue: projection.compiled_call_issue,
            stdlib_body_positions: projection
                .stdlib_body_positions
                .into_iter()
                .map(u32::try_from)
                .collect::<Result<_, _>>()
                .map_err(|err| err.to_string())?,
        };
        if response.compiled_call_issue.is_none() {
            self.next_generation = self
                .next_generation
                .checked_add(1)
                .ok_or_else(|| "prepared link generation exhausted".to_string())?;
            response.generation = Some(self.next_generation);
            self.held = Some(PreparedLink {
                generation: self.next_generation,
                target_triple: request.target_triple.clone(),
                document,
                input,
            });
        }
        Ok(response)
    }

    pub(crate) fn release(&mut self, generation: u64) -> Result<(), String> {
        if generation == 0 || generation > self.next_generation {
            return Err("unknown prepared link generation".into());
        }
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.generation == generation)
        {
            self.held = None;
        }
        Ok(())
    }

    pub(crate) fn take(
        &mut self,
        generation: u64,
        target: &DaemonJobTarget,
    ) -> Result<PreparedLink, String> {
        let Some(held) = self
            .held
            .as_ref()
            .filter(|held| held.generation == generation)
        else {
            return Err("unknown prepared link generation".into());
        };
        let DaemonJobTarget::Native(options) = target;
        if held.target_triple != options.target_triple {
            return Err("target changed after link preparation".into());
        }
        Ok(self.held.take().expect("matched prepared generation"))
    }
}
