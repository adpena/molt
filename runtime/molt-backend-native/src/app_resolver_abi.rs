use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};

pub(crate) const APP_RESOLVER_SYMBOL: &str = "molt_app_resolve_callable";
pub(crate) const APP_RESOLVER_NAMES_SYMBOL: &str = "molt_app_resolver_names";
pub(crate) const APP_RESOLVER_TABLE_SYMBOL: &str = "molt_app_resolver_table";
pub(crate) const APP_RESOLVER_RECORD_BYTES: usize = 16;

pub(crate) fn dump_app_callable_manifest(
    environment: &BackendEnvironment,
    manifest: &crate::passes::AppCallableManifest,
) {
    if !environment.enabled(BackendEnv::MOLT_DUMP_APP_CALLABLE_MANIFEST) {
        return;
    }
    let entries = manifest.entries();
    eprintln!("MOLT_APP_CALLABLE_MANIFEST: count={}", entries.len());
    for (name, kind) in entries {
        eprintln!("MOLT_APP_CALLABLE_MANIFEST: {name} {kind:?}");
    }
}
