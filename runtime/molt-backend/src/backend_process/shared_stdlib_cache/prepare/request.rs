pub(crate) struct NativeStdlibCachePrepare<'a> {
    pub(crate) environment: &'a std::sync::Arc<molt_ir::backend_environment::BackendEnvironment>,
    pub(crate) resources: &'a crate::backend_process::BackendResources,
    pub(crate) code_slots: molt_ir::code_slots::CodeSlotBindings,
    pub(crate) native_output_kind: crate::backend_process::NativeArtifactKind,
    pub(crate) target_triple: Option<&'a str>,
    pub(crate) stdlib_archive_path: Option<&'a str>,
    pub(crate) expected_cache_key: Option<&'a str>,
    pub(crate) expected_cache_manifest: Option<&'a str>,
    pub(crate) have_entry_module: bool,
    pub(crate) entry_module: &'a str,
    pub(crate) explicit_stdlib_modules: Option<&'a molt_ir::stdlib_modules::StdlibModules>,
    pub(crate) log_prefix: &'a str,
    /// Per-build module registry (import bedrock).  Its init symbols root the
    /// stdlib-partition dead-function elimination and it is forwarded to the
    /// application-object compile for blob emission.
    pub(crate) module_registry: Option<molt_backend::ModuleRegistryIR>,
    /// What the resolver of the program gives, with each body that a host calls.
    /// None: no host calls a body, and the reached bodies say the rest.
    pub(crate) callables: Option<molt_backend::passes::AppCallableManifest>,
}

impl NativeStdlibCachePrepare<'_> {
    /// The bodies that no prune may drop.
    pub(super) fn roots(
        &self,
        bind: impl FnMut(&str) -> Option<molt_ir::FunctionId>,
    ) -> molt_ir::FunctionSet {
        let bodies = self.callables.iter().flat_map(|row| &row.compiled_bodies);
        molt_ir::ir::application_roots(self.module_registry.as_ref(), bodies, bind)
    }

    /// Whether a published stdlib archive can serve this build. A build
    /// without an entry module, or one that asks for compilation diagnostics,
    /// always compiles its stdlib.
    pub(crate) fn can_reuse_stdlib_cache(&self) -> bool {
        self.have_entry_module && !self.environment.compilation_diagnostics_requested()
    }
}
