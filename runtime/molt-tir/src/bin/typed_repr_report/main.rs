mod input;
mod json_report;
mod names;
mod pipeline;
mod stats;
#[cfg(test)]
mod tests;

use molt_ir::SimpleIR;
use molt_ir::backend_environment::BackendEnvironment;
use std::io::{self, Write};
use std::process::ExitCode;

/// Process one independent IR at a time. A failure anywhere rejects the batch.
fn report(input: &str, mut output: impl Write) -> Result<bool, String> {
    let environment = BackendEnvironment::capture().map_err(|error| error.to_string())?;
    let mut verified = true;
    let mut documents = serde_json::Deserializer::from_str(input)
        .into_iter::<SimpleIR>()
        .peekable();
    if documents.peek().is_none() {
        return Err("expected SimpleIR JSON".to_owned());
    }
    for (index, document) in documents.enumerate() {
        let ir = document
            .map_err(|err| format!("invalid SimpleIR JSON at input {}: {err}", index + 1))?;
        let (payload, valid) = pipeline::analyze(ir, &environment);
        verified &= valid;
        writeln!(output, "{payload}").map_err(|err| err.to_string())?;
    }
    Ok(verified)
}

fn main() -> ExitCode {
    match input::read_input().and_then(|input| report(&input, io::stdout().lock())) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("typed_repr_report: {err}");
            ExitCode::from(2)
        }
    }
}
