//! The protocol's stdio carrier: one JSON request line on stdin, one JSON
//! response line on stdout, until stdin closes.
//!
//! It speaks the daemon protocol (`protocol`: the same framing, request
//! parser and response encoder) for the messages that need no resident
//! daemon state. Compile jobs stay with the daemon, whose cache owns them.

use std::io::{self, Write};

use super::config::BACKEND_DAEMON_PROTOCOL_VERSION;
use super::protocol::schema_generated::SyntaxFactsRequest;
use super::protocol::{
    DaemonHealthResponse, DaemonRequest, DaemonResponse, daemon_response_payload,
    read_daemon_request_bytes,
};
use super::{stdin_request_limit_bytes, syntax_facts};

fn response(error: Option<String>, pong: bool) -> DaemonResponse {
    DaemonResponse {
        ok: error.is_none(),
        pong,
        jobs: Vec::new(),
        error,
        health: None,
        syntax_facts: None,
    }
}

/// Answer one syntax-facts request on either carrier.
pub(crate) fn serve_protocol_syntax_facts(
    request: &SyntaxFactsRequest,
    health: Option<DaemonHealthResponse>,
) -> DaemonResponse {
    match syntax_facts::serve_syntax_facts(request) {
        Ok(facts) => DaemonResponse {
            syntax_facts: Some(facts),
            health,
            ..response(None, false)
        },
        Err(error) => DaemonResponse {
            health,
            ..response(Some(error), false)
        },
    }
}

fn handle(raw: &[u8]) -> DaemonResponse {
    let request = match DaemonRequest::from_json_bytes(raw) {
        Ok(request) => request,
        Err(error) => return response(Some(format!("invalid request JSON: {error}")), false),
    };
    let version = request.version.unwrap_or(0);
    if version != BACKEND_DAEMON_PROTOCOL_VERSION {
        return response(
            Some(format!(
                "unsupported protocol version {version}; expected {BACKEND_DAEMON_PROTOCOL_VERSION}"
            )),
            false,
        );
    }
    if request.ping.unwrap_or(false) {
        return response(None, true);
    }
    if let Some(facts) = &request.syntax_facts {
        return serve_protocol_syntax_facts(facts, None);
    }
    response(
        Some(String::from(
            "the stdio carrier serves ping and syntax_facts; compile jobs need the daemon",
        )),
        false,
    )
}

/// Serve requests until stdin closes.
pub(crate) fn run_stdio() -> io::Result<()> {
    let limit = stdin_request_limit_bytes();
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut out = io::stdout().lock();
    loop {
        let raw = read_daemon_request_bytes(&mut reader, limit)?;
        if raw.is_empty() {
            return Ok(());
        }
        let mut payload = daemon_response_payload(&handle(&raw))?;
        payload.push(b'\n');
        out.write_all(&payload)?;
        out.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(body: &str) -> serde_json::Value {
        let raw = format!("{{\"version\":{BACKEND_DAEMON_PROTOCOL_VERSION},{body}}}");
        let payload = daemon_response_payload(&handle(raw.as_bytes())).expect("encodes");
        serde_json::from_slice(&payload).expect("one JSON object")
    }

    #[test]
    fn ping_answers_pong_without_daemon_health() {
        let response = request("\"ping\":true");
        assert_eq!(response["ok"], true);
        assert_eq!(response["pong"], true);
        assert!(response.get("health").is_none());
    }

    #[test]
    fn syntax_facts_answer_inline_text_in_request_order() {
        let source = "import os\nX = 1\n";
        let key = syntax_facts_key(source);
        let response = request(&format!(
            "\"syntax_facts\":{{\"target_minor\":15,\"store\":null,\"sources\":[\
             {{\"key\":\"{key}\",\"path\":null,\"text\":{}}}]}}",
            serde_json::to_string(source).expect("json string")
        ));
        assert_eq!(response["ok"], true, "{response}");
        let result = &response["syntax_facts"]["results"][0];
        assert_eq!(result["store"], "disabled");
        assert_eq!(result["facts"]["key"], key.as_str());
        assert_eq!(result["facts"]["outcome"], "facts");
        let bindings = &result["facts"]["names"]["initializer_bindings"];
        assert_eq!(bindings, &serde_json::json!(["X", "os"]));
    }

    #[test]
    fn a_wrong_version_and_compile_jobs_are_refused() {
        let payload = daemon_response_payload(&handle(b"{\"version\":1,\"ping\":true}"))
            .expect("encodes");
        let response: serde_json::Value = serde_json::from_slice(&payload).expect("json");
        assert_eq!(response["ok"], false);
        let response = request("\"jobs\":[]");
        assert_eq!(response["ok"], false);
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|error| error.contains("need the daemon")),
            "{response}"
        );
    }

    fn syntax_facts_key(text: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
