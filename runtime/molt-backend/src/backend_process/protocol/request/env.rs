use molt_backend::backend_environment::{BackendEnv, BackendEnvironment};
use serde_json::Value as JsonValue;

/// Admit request settings into the compiler input owned by this request.
pub(super) fn daemon_request_environment(
    service: &BackendEnvironment,
    obj: &serde_json::Map<String, JsonValue>,
) -> Result<BackendEnvironment, String> {
    let environment = match obj.get("env") {
        None | Some(JsonValue::Null) => service.empty_request(),
        Some(JsonValue::Object(env)) => service
            .from_request(env)
            .map_err(|err| format!("request.env: {err}"))?,
        Some(_) => return Err("request.env must be an object".to_string()),
    };
    if let Some(symbols) = environment.get(BackendEnv::MOLT_STDLIB_MODULES) {
        molt_backend::parse_stdlib_modules(symbols).map_err(|error| error.to_string())?;
    }
    Ok(environment)
}
