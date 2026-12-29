//! An image record identifies an existing standalone object. Neither a
//! digest by itself nor a missing object grants permission to emit bytes.
use super::{Module, Plan, Target};
use crate::backend_process::BackendResources;
use molt_backend::tir::cache::{CompilationCache, CompilationCacheWriteError};
use molt_backend::{CompileOutput, SimpleBackend};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    pub functions: usize,
    pub operations: usize,
    pub code_slots: usize,
    pub registry_rows: usize,
}

#[derive(Serialize, Deserialize)]
struct Record {
    object: [u8; 32],
    shape: Shape,
}

pub(super) struct Action {
    store: CompilationCache,
    key: String,
}

impl Action {
    /// This projection uses only the provider image. No read answer from
    /// the flow solver reaches a body. Keep the binding and its inputs
    /// together if the lowerer starts to specialize those reads.
    pub(super) fn open(
        plan: &Plan<'_>,
        target: &Target<'_>,
        resources: &BackendResources,
    ) -> io::Result<Option<Self>> {
        let Target {
            store,
            minor,
            sys_platform,
            version_micro,
            version_release,
            version_serial,
        } = target;
        if !Path::new(store).is_absolute()
            || !plan.invalid.is_empty()
            || resources.emission_scope.wire().is_some()
            || !resources
                .environment
                .is_set(molt_ir::backend_environment::BackendEnv::MOLT_CACHE)
            || plan.modules.iter().any(|(_, module)| match module {
                Err(_) => true,
                // An external decoder can supply a different text for
                // the same bytes. It has no retained binding here.
                Ok(Module::Source(unit)) => unit.capture.is_none(),
                Ok(Module::Namespace { .. }) => false,
            })
        {
            return Ok(None);
        }
        // Invalid environment inputs must still reach ordinary admission.
        let environment = &resources.environment;
        if !matches!(
            crate::backend_process::shared_stdlib_archive_path_from_env(environment),
            Ok(None)
        ) || molt_backend::stdlib_modules_from_env(environment).is_err()
        {
            return Ok(None);
        }
        let Some((cache, mut key)) = SimpleBackend::image_action(environment, &resources.product)?
        else {
            return Ok(None);
        };
        key.digest_field(b"inputs", |mut writer| {
            rmp_serde::encode::write_named(
                &mut writer,
                &(
                    store,
                    minor.minor(),
                    sys_platform,
                    version_micro,
                    version_release,
                    version_serial,
                    plan.entry,
                    plan.absent,
                    plan.excluded,
                    &plan.modules,
                ),
            )
            .map_err(|e| e.to_string())
        })
        .map_err(io::Error::other)?;
        Ok(Some(Self {
            store: cache,
            key: key.finish_hex(),
        }))
    }

    pub(super) fn restore(&mut self) -> io::Result<Option<(CompileOutput, Shape)>> {
        let Some(record) = self.store.get(&self.key) else {
            return Ok(None);
        };
        let Record { object, shape } = rmp_serde::from_slice(&record).map_err(io::Error::other)?;
        Ok(SimpleBackend::restore_standalone(&mut self.store, &object)?
            .map(|output| (output, shape)))
    }

    pub(super) fn remember(mut self, object: [u8; 32], shape: Shape) -> io::Result<()> {
        let bytes = rmp_serde::to_vec(&Record { object, shape }).map_err(io::Error::other)?;
        match self.store.put(&self.key, &bytes) {
            Ok(()) => Ok(()),
            Err(CompilationCacheWriteError::Integrity(problem)) => Err(io::Error::other(problem)),
            Err(CompilationCacheWriteError::Unavailable(problem)) => {
                eprintln!("MOLT_CACHE: image record unavailable: {problem}");
                Ok(())
            }
        }
    }
}
