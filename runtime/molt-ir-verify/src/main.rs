//! Long-lived NDJSON transport for the canonical `molt-ir` structural verifier.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_IR_VERIFY");

use std::io::{self, BufRead, Write};

use molt_host_process::{current_process_cpu_time, current_process_peak_rss_bytes};
use molt_ir::{FunctionIR, PgoProfileIR, SimpleIR, verify_simple_ir};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct UncheckedSimpleIr {
    functions: Vec<FunctionIR>,
    #[serde(default)]
    profile: Option<PgoProfileIR>,
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    ir: UncheckedSimpleIr,
}

#[derive(Serialize)]
struct MeasuredReport {
    #[serde(flatten)]
    verification: molt_ir::SimpleIrVerificationReport,
    verifier_pid: u32,
    verifier_cpu_seconds: f64,
    verifier_lifetime_peak_rss_bytes: u64,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Outcome {
    Verified { id: u64, report: MeasuredReport },
    Invalid { transport_error: String },
}

#[derive(Serialize)]
struct Response {
    schema: &'static str,
    #[serde(flatten)]
    outcome: Outcome,
}

fn check(line: String) -> Outcome {
    // Time decoding and verification. Never charge time blocked on a request.
    let start = current_process_cpu_time();
    let request = match serde_json::from_str::<Request>(&line) {
        Ok(request) => request,
        Err(error) => {
            return Outcome::Invalid {
                transport_error: error.to_string(),
            };
        }
    };
    // Large modules need not retain both their wire buffer and verification state.
    drop(line);
    let verification = verify_simple_ir(&SimpleIR {
        functions: request.ir.functions,
        profile: request.ir.profile,
    });
    let elapsed = start.and_then(|before| current_process_cpu_time()?.checked_sub(before));
    Outcome::Verified {
        id: request.id,
        report: MeasuredReport {
            verification,
            verifier_pid: std::process::id(),
            verifier_cpu_seconds: elapsed.unwrap_or_default().as_secs_f64(),
            verifier_lifetime_peak_rss_bytes: current_process_peak_rss_bytes().unwrap_or_default(),
        },
    }
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let line = line?;
        if !line.trim().is_empty() {
            serde_json::to_writer(
                &mut stdout,
                &Response {
                    schema: "molt.simple-ir-verification.v2",
                    outcome: check(line),
                },
            )?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
    Ok(())
}
