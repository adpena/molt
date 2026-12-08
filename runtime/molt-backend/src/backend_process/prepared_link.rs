use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::stdlib_modules::StdlibModules;

#[cfg(molt_backend_daemon)]
use molt_ir::addressed_program::FunctionDigest;

#[cfg(molt_backend_daemon)]
use crate::backend_process::daemon::{DaemonCache, StdlibPlanLease};
use crate::backend_process::input::content::AddressedInputIdentity;
use crate::backend_process::protocol::DaemonJobTarget;
use crate::backend_process::protocol::schema_generated::{LinkPrepareRequest, LinkPrepareResponse};

pub(crate) struct PreparedLink {
    generation: u64,
    target_triple: Option<String>,
    pub(crate) document: PreparedProgram,
    pub(crate) input: AddressedInputIdentity,
    #[cfg(molt_backend_daemon)]
    pub(crate) retained_stdlib: Option<StdlibPlanLease>,
}

pub(crate) enum PreparedProgram {
    Materialized(Box<molt_backend::BackendIrDocument>),
    #[cfg(molt_backend_daemon)]
    Addressed(Box<molt_ir::addressed_program::ResolvedProgram>),
}

/// One admitted generation per connection, released with the connection.
#[derive(Default)]
pub(crate) struct PreparedLinkSession {
    next_generation: u64,
    held: Option<PreparedLink>,
    #[cfg(molt_backend_daemon)]
    pending_stdlib: Option<StdlibPlanLease>,
}

impl PreparedLinkSession {
    /// Body probes can evict this plan from resident storage. Keep one
    /// candidate under the same connection lease across retries of this order.
    #[cfg(molt_backend_daemon)]
    pub(crate) fn pin_stdlib(
        &mut self,
        order: &[FunctionDigest],
        target: Option<&str>,
        cache: &DaemonCache,
    ) {
        if self.held.is_some() {
            self.discard_stdlib_attempt();
            return;
        }
        if self
            .pending_stdlib
            .as_ref()
            .is_some_and(|pending| pending.plan().covers_order(order.iter().copied(), target))
        {
            return;
        }
        self.pending_stdlib = None;
        self.pending_stdlib = cache.pin_stdlib(order, target);
    }

    #[cfg(molt_backend_daemon)]
    pub(crate) fn discard_stdlib_attempt(&mut self) {
        self.pending_stdlib = None;
    }

    pub(crate) fn prepare(
        &mut self,
        environment: &BackendEnvironment,
        request: &LinkPrepareRequest,
        document: PreparedProgram,
        input: AddressedInputIdentity,
    ) -> Result<LinkPrepareResponse, String> {
        #[cfg(not(molt_backend_daemon))]
        let _ = environment;
        #[cfg(molt_backend_daemon)]
        let retained_stdlib = self.pending_stdlib.take();
        let modules = StdlibModules::from_wire_names(request.stdlib_modules.clone());
        let stdlib = (!modules.is_empty()).then_some(molt_backend::passes::StdlibProjectionRoots {
            entry_module: &request.entry_module,
            modules: &modules,
            symbols: &request.stdlib_roots,
        });
        let projection = match &document {
            PreparedProgram::Materialized(document) => {
                molt_backend::passes::project_link_requirements(
                    document,
                    &request.compiled_symbol_prefixes,
                    stdlib,
                )
            }
            #[cfg(molt_backend_daemon)]
            PreparedProgram::Addressed(program) => {
                molt_backend::passes::project_addressed_link_requirements(
                    program,
                    &request.compiled_symbol_prefixes,
                    stdlib,
                )
            }
        };
        #[cfg(molt_backend_daemon)]
        if let PreparedProgram::Addressed(program) = &document
            && environment.enabled(molt_ir::backend_environment::BackendEnv::MOLT_BACKEND_TIMING)
        {
            use molt_ir::addressed_program::BodyOrigin;
            let mut counts = [0; 3];
            let mut unopened_ops = 0;
            for &position in &projection.stdlib_body_positions {
                let id = molt_ir::FunctionId::from_index(position);
                match program.body_origin(id) {
                    Some(BodyOrigin::ShippedWire) => counts[0] += 1,
                    Some(BodyOrigin::CompilerOwned) => counts[1] += 1,
                    Some(BodyOrigin::ResidentWire) => {
                        counts[2] += 1;
                        unopened_ops += program.operation_count(id);
                    }
                    None => unreachable!("prepared-link projection does not open original bodies"),
                }
            }
            eprintln!(
                "MOLT_BACKEND_TIMING: addressed link stdlib_wire_admitted={} stdlib_compiler_owned={} stdlib_resident_unopened={} stdlib_resident_unopened_ops={unopened_ops}",
                counts[0], counts[1], counts[2],
            );
        }
        let mut response = LinkPrepareResponse {
            generation: None,
            missing_functions: Vec::new(),
            runtime_symbols: projection
                .runtime_entries
                .into_iter()
                .map(|entry| entry.symbol().to_owned())
                .collect(),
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
                #[cfg(molt_backend_daemon)]
                retained_stdlib,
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
            .as_mut()
            .filter(|held| held.generation == generation)
        else {
            return Err("unknown prepared link generation".into());
        };
        let DaemonJobTarget::Native(options) = target;
        if held.target_triple != options.target_triple {
            #[cfg(molt_backend_daemon)]
            {
                held.retained_stdlib = None;
            }
            return Err("target changed after link preparation".into());
        }
        Ok(self.held.take().expect("matched prepared generation"))
    }
}
