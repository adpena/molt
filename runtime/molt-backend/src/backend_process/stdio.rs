//! The protocol's stdio carrier: one JSON request line on stdin, one JSON
//! response line on stdout, until stdin closes.
//!
//! It speaks the daemon protocol (`protocol`: the same framing, request
//! parser and response encoder) for the messages that need no resident
//! daemon state. Compile jobs stay with the daemon, whose cache owns them.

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
        jobs: Vec::new(),
        error,
        health: None,
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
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

fn handle_answer(
    raw: &[u8],
    owners: &mut OwnerSession,
) -> (DaemonResponse, Option<PendingRecords>) {
    let request = match DaemonRequest::from_json_bytes(raw) {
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
    if let Some(batch) = &request.program_revision {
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
    if let Some(batch) = &request.owner_scans {
        return (
            match owners.answer(batch) {
                Ok(batch) => DaemonResponse {
                    owner_scans: Some(batch),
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
pub(crate) fn run_stdio() -> io::Result<()> {
    let limit = stdin_request_limit_bytes();
    let mut owners = OwnerSession::default();
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut out = io::stdout().lock();
    loop {
        let raw = read_daemon_request_bytes(&mut reader, limit)?;
        if raw.is_empty() {
            return Ok(());
        }
        let (answer, records) = handle_answer(&raw, &mut owners);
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
        let payload = daemon_response_payload(&handle_answer(&raw, &mut OwnerSession::default()).0)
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
        let syntax = syntax_facts::inline_test_request(source);
        let response = request(json!({"syntax_facts": syntax}));
        assert_eq!(response["ok"], true, "{response}");
        let result = &response["syntax_facts"]["results"][0];
        assert_eq!(result["store"], "disabled");
        assert_eq!(result["facts"]["key"], syntax.sources[0].key.as_str());
        assert_eq!(result["facts"]["outcome"], "facts");
        let bindings = &result["facts"]["names"]["initializer_bindings"];
        assert_eq!(bindings, &serde_json::json!(["X", "os"]));
    }

    #[test]
    fn a_wrong_version_and_compile_jobs_are_refused() {
        let payload = daemon_response_payload(
            &handle_answer(
                b"{\"version\":1,\"ping\":true}",
                &mut OwnerSession::default(),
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
