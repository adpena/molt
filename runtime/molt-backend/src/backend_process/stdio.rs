//! The protocol's stdio carrier: one JSON request line on stdin, one JSON
//! response line on stdout, until stdin closes.
//!
//! It speaks the daemon protocol (`protocol`: the same framing, request
//! parser and response encoder) for the messages that need no resident
//! daemon state and for prepared link operations on the held program.
//! Direct cache-addressed compile jobs stay with the daemon.

use molt_ir::backend_environment::BackendEnvironment;
use std::io::{self, Write};

use super::config::BACKEND_DAEMON_PROTOCOL_VERSION;
use super::owner_scans::OwnerSession;
use super::protocol::schema_generated::SyntaxFactsRequest;
use super::protocol::{
    DaemonHealthResponse, DaemonRequest, DaemonResponse, daemon_response_payload,
    read_daemon_request_bytes,
};
use super::syntax_facts::PendingRecords;
use super::{stdin_request_limit_bytes, syntax_facts};

fn response(error: Option<String>, pong: bool) -> DaemonResponse {
    DaemonResponse {
        ok: error.is_none(),
        pong,
        held_link: pong && cfg!(feature = "native-backend"),
        jobs: Vec::new(),
        error,
        health: None,
        syntax_facts: None,
        import_inventory: None,
        program_revision: None,
        image: None,
        link_prepare: None,
    }
}

/// Answer one syntax-facts request on either carrier, with the records to
/// persist once the response is on its way.
pub(super) fn serve_protocol_syntax_facts(
    request: &SyntaxFactsRequest,
    health: Option<DaemonHealthResponse>,
    owners: &mut OwnerSession,
) -> (DaemonResponse, Option<PendingRecords>) {
    match syntax_facts::serve_syntax_facts(request, owners) {
        Ok((facts, records)) => (
            DaemonResponse {
                syntax_facts: Some(facts),
                health,
                ..response(None, false)
            },
            Some(records),
        ),
        Err(error) => (
            DaemonResponse {
                health,
                ..response(Some(error), false)
            },
            None,
        ),
    }
}

#[derive(Default)]
struct StdioSession {
    capture_destination: Option<std::ffi::OsString>,
    resources: super::BackendResources,
    owners: OwnerSession,
    images: super::image::Observations,
    #[cfg(feature = "native-backend")]
    prepared: super::prepared_link::PreparedLinkSession,
}

#[cfg(feature = "native-backend")]
impl StdioSession {
    fn prepare_link(
        &mut self,
        environment: &BackendEnvironment,
        request: &super::protocol::schema_generated::LinkPrepareRequest,
    ) -> Result<super::protocol::schema_generated::LinkPrepareResponse, String> {
        let (document, input) =
            super::read_captured_mixed_msgpack(Some(&request.ir_path), |lease| {
                self.owners.take_initializers(
                    lease
                        .digests()
                        .iter()
                        .copied()
                        .filter(|digest| !lease.ships(digest)),
                )
            })
            .map_err(|error| error.to_string())?;
        self.prepared.prepare(
            environment,
            request,
            super::prepared_link::PreparedProgram::Materialized(Box::new(document)),
            input,
        )
    }

    fn compile_link(
        &mut self,
        environment: &std::sync::Arc<BackendEnvironment>,
        job: super::protocol::DaemonJobRequest,
    ) -> super::protocol::DaemonJobResponse {
        use super::job_response::{daemon_job_error_response, daemon_job_success_response};
        use super::native_job::{CompiledJobOutput, ResolvedJobTarget};
        use super::origin::{EmissionOrigin, ProducerKind};
        let compile = || -> Result<EmissionOrigin, String> {
            let super::protocol::DaemonIrSource::Prepared(generation) = job.ir_source else {
                return Err("stdio requires a prepared link generation".into());
            };
            let target = ResolvedJobTarget::resolve(environment, &job)?;
            let held = self.prepared.take(generation, &job.target)?;
            let super::prepared_link::PreparedProgram::Materialized(document) = held.document
            else {
                return Err("stdio link preparation requires a materialized lease".into());
            };
            let resources = &self.resources;
            let CompiledJobOutput::WrittenToPath(artifact) =
                self.owners.publish_program_output(|| {
                    target.compile(environment, *document, "MOLT_BACKEND(stdio)", resources)
                })?;
            Ok(EmissionOrigin::new(
                &self.resources.emission_scope,
                ProducerKind::OneShot,
                held.input,
                artifact,
            ))
        };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(compile)) {
            Ok(Ok(origin)) => daemon_job_success_response(job.id, Vec::new(), origin),
            Ok(Err(error)) => daemon_job_error_response(job.id, error),
            Err(panic) => {
                let detail = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                daemon_job_error_response(job.id, format!("backend compile panicked: {detail}"))
            }
        }
    }
}

fn handle_answer(
    raw: &[u8],
    session: &mut StdioSession,
) -> (DaemonResponse, Option<PendingRecords>) {
    let request = match DaemonRequest::from_json_bytes(&session.resources.environment, raw) {
        Ok(request) => request,
        Err(error) => {
            return (
                response(Some(format!("invalid request JSON: {error}")), false),
                None,
            );
        }
    };
    let version = request.version.unwrap_or(0);
    if version != BACKEND_DAEMON_PROTOCOL_VERSION {
        return (
            response(
                Some(format!(
                    "unsupported protocol version {version}; expected {BACKEND_DAEMON_PROTOCOL_VERSION}"
                )),
                false,
            ),
            None,
        );
    }
    if request.ping.unwrap_or(false) {
        return (response(None, true), None);
    }
    if request.image.is_some() {
        return (
            match session.images.observe(&mut session.owners, &request) {
                Ok(report) => DaemonResponse {
                    image: Some(report),
                    ..response(None, false)
                },
                Err(error) => response(Some(error), false),
            },
            None,
        );
    }
    #[cfg(feature = "native-backend")]
    if let Some(link) = &request.link_release {
        if request.jobs.is_some()
            || request.link_prepare.is_some()
            || request.program_revision.is_some()
            || request.import_inventory.is_some()
            || request.syntax_facts.is_some()
        {
            return (
                response(
                    Some("link release requires a separate request".into()),
                    false,
                ),
                None,
            );
        }
        return (
            response(session.prepared.release(link.generation).err(), false),
            None,
        );
    }
    #[cfg(feature = "native-backend")]
    if let Some(link) = &request.link_prepare {
        if request.jobs.is_some()
            || request.program_revision.is_some()
            || request.import_inventory.is_some()
            || request.syntax_facts.is_some()
        {
            return (
                response(
                    Some("link preparation requires a separate request".into()),
                    false,
                ),
                None,
            );
        }
        return (
            match session.prepare_link(&request.environment, link) {
                Ok(report) => DaemonResponse {
                    link_prepare: Some(report),
                    ..response(None, false)
                },
                Err(error) => response(Some(error), false),
            },
            None,
        );
    }
    let owners = &mut session.owners;
    if let Some(batch) = &request.program_revision {
        if let Err(error) =
            super::owner_scans::capture_request(&mut session.capture_destination, batch)
        {
            return (
                response(
                    Some(format!("corpus request capture failed: {error}")),
                    false,
                ),
                None,
            );
        }
        return (
            match owners.settle_program(batch) {
                Ok(batch) => DaemonResponse {
                    program_revision: Some(batch),
                    ..response(None, false)
                },
                Err(error) => response(Some(error), false),
            },
            None,
        );
    }
    if let Some(batch) = &request.import_inventory {
        return (
            match owners.import_inventory(batch) {
                Ok(batch) => DaemonResponse {
                    import_inventory: Some(batch),
                    ..response(None, false)
                },
                Err(error) => response(Some(error), false),
            },
            None,
        );
    }
    if let Some(facts) = &request.syntax_facts {
        return serve_protocol_syntax_facts(facts, None, owners);
    }
    #[cfg(feature = "native-backend")]
    if let Some(mut jobs) = request.jobs
        && jobs.len() == 1
        && matches!(
            jobs[0].ir_source,
            super::protocol::DaemonIrSource::Prepared(_)
        )
    {
        let job = session.compile_link(&request.environment, jobs.pop().expect("one prepared job"));
        return (
            DaemonResponse {
                jobs: vec![job],
                ..response(None, false)
            },
            None,
        );
    }
    (
        response(
            Some(String::from(
                "the stdio carrier serves ping and syntax_facts; compile jobs need the daemon",
            )),
            false,
        ),
        None,
    )
}

/// Serve requests until stdin closes.
pub(crate) fn run_stdio(resources: super::BackendResources) -> io::Result<()> {
    let limit = stdin_request_limit_bytes();
    let mut session = StdioSession {
        capture_destination: resources
            .environment
            .var_os(molt_ir::backend_environment::BackendEnv::MOLT_CORPUS_REQUEST_PATH),
        resources,
        ..Default::default()
    };
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut out = io::stdout().lock();
    loop {
        let raw = read_daemon_request_bytes(&mut reader, limit)?;
        if raw.is_empty() {
            return Ok(());
        }
        let (answer, records) = handle_answer(&raw, &mut session);
        let mut payload = daemon_response_payload(&answer)?;
        payload.push(b'\n');
        out.write_all(&payload)?;
        out.flush()?;
        // The CLI continues while the computed records are published.
        if let Some(records) = records {
            records.persist();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn request(mut body: Value) -> Value {
        body["version"] = json!(BACKEND_DAEMON_PROTOCOL_VERSION);
        let raw = serde_json::to_vec(&body).expect("request encodes");
        let payload = daemon_response_payload(&handle_answer(&raw, &mut StdioSession::default()).0)
            .expect("encodes");
        serde_json::from_slice(&payload).expect("one JSON object")
    }

    #[test]
    fn ping_answers_pong_without_daemon_health() {
        let response = request(json!({"ping": true}));
        assert_eq!(response["ok"], true);
        assert_eq!(response["pong"], true);
        assert!(response.get("health").is_none());
    }

    #[test]
    fn syntax_facts_answer_inline_text_in_request_order() {
        let source = "import os\nX = 1\n";
        let mut syntax = syntax_facts::inline_test_request(source);
        syntax.sources.extend(
            syntax_facts::inline_test_request("async def task(): pass\ndef stream(): yield 1\n")
                .sources,
        );
        let response = request(json!({"syntax_facts": syntax}));
        assert_eq!(response["ok"], true, "{response}");
        let result = &response["syntax_facts"]["results"][0];
        assert_eq!(result["store"], "disabled");
        assert_eq!(result["facts"]["key"], syntax.sources[0].key.as_str());
        assert!(result["facts"]["refusal"].is_null());
        let bindings = &result["facts"]["names"]["initializer_bindings"];
        assert_eq!(bindings, &serde_json::json!(["X", "os"]));

        let second = &response["syntax_facts"]["results"][1]["facts"];
        assert_eq!(second["key"], syntax.sources[1].key.as_str());
        assert_eq!(second["names"]["needs_body_publication"], true);

        // Only the settled callable response owns body refusals. Source
        // keys use CPython names.
        let store = tempfile::tempdir().unwrap();
        let publication = request(json!({
            "program_revision": {
                "operation": 1, "revision": 1, "target_minor": 15,
                "callables": {
                    "store": store.path(),
                    "fixed_imports": [],
                    "modules": [{
                        "source": syntax.sources[1],
                        "context": {
                            "module": "sample", "symbol": "pyinit.sample",
                            "function_prefix": "py.sample.", "filename": "sample.py",
                            "mode": "imported", "requires_app_bindings": false,
                            "global_layout": [],
                            "import_hook": "canonical", "frame_locals": "stable",
                            "own_namespace_deletes": []
                        }
                    }]
                }
            }
        }));
        assert_eq!(publication["ok"], true, "{publication}");
        let rows = &publication["program_revision"]["callables"][0]["refusals"];
        // A refusal to enter a callable names the declaration. The
        // untouched suite is reported separately against the same root.
        let rows = rows.as_array().expect("callable refusals");
        assert_eq!(rows.len(), 4, "{publication}");
        for (index, (owner, node, unopened)) in [
            ("AsyncFunctionDef", "async_function_def", 1),
            ("FunctionDef", "function_def", 3),
        ]
        .into_iter()
        .enumerate()
        {
            let root = &rows[index];
            assert_eq!(root["owner"]["kind"], owner, "{publication}");
            assert_eq!(root["cause"], "execution_kind");
            assert_eq!(root["node"], node);
            assert_eq!(root["provenance"], "root");
            assert_eq!(root["site"], root["owner"]);
            let region = &rows[index + 2];
            assert_eq!(region["provenance"], "not_examined");
            assert_eq!(region["origin"], root["site"]);
            assert_eq!(region["unopened_nodes"], unopened);
        }
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn filesystem_request_resolves_and_schedules_one_held_program() {
        use crate::backend_process::protocol::schema_generated as wire;
        use molt_ir::content_digest::bytes_to_lower_hex;

        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let external = cwd.join("external");
        std::fs::create_dir(&external).unwrap();
        std::fs::write(external.join("vendor.py"), "flag = True\n").unwrap();
        std::fs::write(cwd.join("app.py"), "import helper\n").unwrap();
        let body = "value = 42\n";
        std::fs::write(cwd.join("helper.py"), body).unwrap();
        std::fs::write(cwd.join("only_for_lowering.py"), "raise RuntimeError()\n").unwrap();
        let mut session = StdioSession::default();
        let mut revision = json!({
            "operation": 1,
            "revision": 1,
            "target_minor": 15,
            "filesystem": {
                "cwd": cwd,
                "selectors": [{"kind": "file", "value": "app.py"}],
                "roots": [
                    {"kind": "program", "path": cwd},
                    {"kind": "external", "path": external},
                ],
                "search": [0, 1],
                "aliases": [],
                "external_packages": [],
                "explicit_roots": [],
                "core_roots": [],
                "providers": [],
                "machinery_roots": [],
                "machinery_implementation": [],
                "native_source_packages": [],
                "native_support": [],
                "assessments": [],
                "canonical_imports": true,
                "diagnostic_authority": vec![0_u8; 32],
                "normal_none_intrinsics": [0, 0, 0, 0]
            }
        });
        let mut exchange = |revision: &serde_json::Value| {
            let wire =
                json!({"version": BACKEND_DAEMON_PROTOCOL_VERSION, "program_revision": revision});
            handle_answer(&serde_json::to_vec(&wire).unwrap(), &mut session).0
        };
        let has = |graph: &wire::ProgramFilesystemResult, name: &str| {
            graph.module_names.iter().any(|row| row == name)
        };
        let entry_names = |graph: &wire::ProgramFilesystemResult| {
            graph
                .entries
                .iter()
                .map(|entry| graph.module_names[entry.module.unwrap() as usize].clone())
                .collect::<Vec<_>>()
        };
        std::fs::write(cwd.join("helper.py"), "import vendor\n").unwrap();
        let denied = exchange(&revision);
        assert!(
            denied.error.is_some_and(|message| {
                message.contains("module \"helper\" imports \"vendor\"")
                    && message.contains("external static package")
            }),
            "a transitive request cannot silently make an external source eligible"
        );
        revision["operation"] = json!(2);
        revision["filesystem"]["external_packages"] = json!(["vendor"]);
        let admitted = exchange(&revision);
        assert!(admitted.ok, "{:?}", admitted.error);
        assert!(has(
            &admitted.program_revision.unwrap().filesystem.unwrap(),
            "vendor"
        ));

        #[cfg(molt_backend_daemon)]
        {
            // A different connection must not inherit authority from the
            // admitted program, or overlook a new higher-priority source.
            let workspace = std::sync::Mutex::default();
            let run = |request: &serde_json::Value| {
                let mut owners = OwnerSession::default();
                owners.observe_graph(&workspace);
                let answer =
                    owners.settle_program(&serde_json::from_value(request.clone()).unwrap())?;
                owners.accept_graph(&workspace);
                Ok::<_, String>(answer.filesystem.unwrap())
            };
            assert!(has(&run(&revision).unwrap(), "vendor"));
            let mut restricted = revision.clone();
            restricted["filesystem"]["external_packages"] = json!([]);
            assert!(
                run(&restricted)
                    .unwrap_err()
                    .contains("external static package")
            );
            let shadow = cwd.join("vendor.py");
            std::fs::write(&shadow, "flag = False\n").unwrap();
            let next = run(&revision).unwrap();
            let slot = next
                .module_names
                .iter()
                .position(|s| s == "vendor")
                .unwrap();
            assert_eq!(next.modules[slot].location.as_ref().unwrap().root, 0);
            std::fs::remove_file(shadow).unwrap();
        }

        let package = external.join("physical-entry");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("__init__.py"), "").unwrap();
        std::fs::write(package.join("__main__.py"), "import plugin.first\n").unwrap();
        std::fs::write(package.join("first.py"), "import plugin.second\n").unwrap();
        std::fs::write(package.join("second.py"), "value = 42\n").unwrap();
        let mut package_entry = revision.clone();
        package_entry["operation"] = json!(3);
        package_entry["filesystem"]["external_packages"] = json!([]);
        package_entry["filesystem"]["selectors"] = json!([{"kind": "module", "value": "plugin"}]);
        package_entry["filesystem"]["roots"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind": "alias", "path": package}));
        package_entry["filesystem"]["aliases"] = json!([{"package": "plugin", "root": 2}]);
        let admitted = exchange(&package_entry);
        assert!(admitted.ok, "{:?}", admitted.error);
        let entry = admitted.program_revision.unwrap().filesystem.unwrap();
        assert_eq!(entry_names(&entry), ["plugin.__main__"]);
        assert!(has(&entry, "plugin.second"));

        std::fs::write(cwd.join("helper.py"), body).unwrap();
        std::fs::write(external.join("unused.py"), "flag = False\n").unwrap();
        std::fs::write(
            cwd.join("app.py"),
            "import helper\nimport extension\n\ndef dormant():\n    import cold_extension\n    import only_for_lowering\n",
        )
        .unwrap();
        revision["operation"] = json!(4);
        revision["filesystem"]["external_packages"] = json!([]);
        revision["filesystem"]["native_source_packages"] = json!(["extension"]);
        revision["filesystem"]["providers"] = json!([
            {
                "name": "extension",
                "kind": "refused_native_artifact",
                "runtime_imports": [],
                "python_exports": [],
            },
            {
                "name": "implementation",
                "kind": "native_artifact",
                "python_exports": ["extension", "helper"],
                "sha256": vec![1; 32],
                "runtime_imports": ["vendor"],
            },
            {
                "name": "cold_extension",
                "kind": "native_artifact",
                "sha256": vec![2; 32],
                "runtime_imports": ["unused"],
                "python_exports": [],
            },
        ]);
        let answer = exchange(&revision);
        assert!(answer.ok, "{:?}", answer.error);
        let result = answer.program_revision.unwrap();
        let graph = result.filesystem.unwrap();
        assert_eq!(entry_names(&graph), ["app"]);
        // The working directory is the program root CPython puts first.
        assert_eq!(graph.entries[0].path_root, Some(0));
        let helper_key = syntax_facts::text_key(body);
        let helper = graph
            .module_names
            .iter()
            .position(|name| name == "helper")
            .map(|slot| &graph.modules[slot])
            .unwrap();
        assert_eq!(
            helper.syntax_sha256.as_deref().map(bytes_to_lower_hex),
            Some(helper_key.clone())
        );
        assert_eq!(
            helper
                .location
                .as_ref()
                .map(|at| (at.root, at.relative_path.as_str())),
            Some((0, "helper.py"))
        );
        let plan = result.lowering.unwrap();
        let application = plan.modules.iter().find(|row| row.name == "app").unwrap();
        let requests = |name: &str| {
            plan.requests
                .iter()
                .any(|&slot| plan.closure_names[slot as usize] == name)
        };
        let reaches = |name: &str| {
            plan.closures[application.closure as usize]
                .modules
                .iter()
                .any(|&slot| plan.closure_names[slot as usize] == name)
        };
        assert!(requests("helper") && reaches("helper"));
        assert!(has(&graph, "vendor"));
        assert!(!has(&graph, "unused"));
        assert!(!has(&graph, "only_for_lowering"));
        assert!(requests("only_for_lowering") && reaches("only_for_lowering"));
        assert!(!requests("unused"));

        // A modified source path cannot change this operation's held input.
        // The initializer request carries a source identity, with no bytes or path.
        std::fs::remove_file(cwd.join("helper.py")).unwrap();
        revision["filesystem"] = serde_json::Value::Null;
        revision["previous"] = json!(1);
        revision["initializers"] = json!({
            "store": cwd,
            "hold_for_link": false,
            "fixed_imports": [],
            "modules": [{
                "source": {"key": helper_key, "support_roots": []},
                "context": {
                    "module": "helper",
                    "symbol": "pyinit.helper",
                    "function_prefix": "py.helper.",
                    "filename": "helper.py",
                    "mode": "imported",
                    "requires_app_bindings": false,
                    "global_layout": [],
                    "import_hook": "observe_frame",
                    "frame_locals": "may_write",
                    "own_namespace_deletes": []
                }
            }]
        });
        let answer = exchange(&revision);
        assert!(answer.ok, "{:?}", answer.error);
        let result = answer.program_revision.unwrap();
        assert_eq!(result.initializers.len(), 1);
        assert!(!result.initializers[0].source_parsed);
        revision["initializers"]["modules"][0]["source"]["key"] = json!("0".repeat(64));
        let unexpected = exchange(&revision);
        assert!(
            unexpected
                .error
                .is_some_and(|error| error.contains("does not match held source")),
            "a new source digest cannot replace the held program"
        );
    }

    #[test]
    fn a_wrong_version_and_compile_jobs_are_refused() {
        let payload = daemon_response_payload(
            &handle_answer(
                b"{\"version\":1,\"ping\":true}",
                &mut StdioSession::default(),
            )
            .0,
        )
        .expect("encodes");
        let response: serde_json::Value = serde_json::from_slice(&payload).expect("json");
        assert_eq!(response["ok"], false);
        let response = request(json!({"jobs": []}));
        assert_eq!(response["ok"], false);
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|error| error.contains("need the daemon")),
            "{response}"
        );
    }
}
