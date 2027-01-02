//! Why code generation gave no object: each cause, on the wire.

use molt_backend::{NativeApplicationError, ObjectStep};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "cause", content = "detail")]
pub(super) enum CodegenCause {
    /// A function reference does not resolve.
    Reference(String),
    /// An operation or a slot of the program fails admission.
    Operation {
        function: String,
        operation: usize,
        message: String,
    },
    /// The file of the final program has no complete content.
    FinalProgram(String),
    /// The generator made no code of one body.
    Body { function: String, message: String },
    /// Each body has code, and this step gave no object.
    Object { step: ObjectStep, message: String },
}

/// Each cause of `error`. The match is closed, so a new cause of the code
/// generator needs its wire form here.
pub(super) fn causes(error: &NativeApplicationError) -> Vec<CodegenCause> {
    let cause = match error {
        NativeApplicationError::Bodies(faults) => {
            return faults
                .iter()
                .map(|fault| CodegenCause::Body {
                    function: fault.function().to_owned(),
                    message: fault.to_string(),
                })
                .collect();
        }
        NativeApplicationError::FunctionReferences(error) => {
            CodegenCause::Reference(error.to_string())
        }
        NativeApplicationError::Admission(row) => CodegenCause::Operation {
            function: row.function.clone(),
            operation: row.op_index,
            message: row.shape.to_string(),
        },
        NativeApplicationError::FinalProgram(error) => CodegenCause::FinalProgram(error.clone()),
        NativeApplicationError::Object(fault) => CodegenCause::Object {
            step: fault.step,
            message: fault.to_string(),
        },
    };
    vec![cause]
}

/// One line for each cause.
pub(super) fn text(causes: &[CodegenCause]) -> String {
    let line = |cause: &CodegenCause| match cause {
        CodegenCause::Reference(message) => message.clone(),
        CodegenCause::Operation {
            function,
            operation,
            message,
        } => format!("function `{function}` op#{operation}: {message}"),
        CodegenCause::FinalProgram(message) => format!("final program: {message}"),
        CodegenCause::Body { message, .. } | CodegenCause::Object { message, .. } => {
            message.clone()
        }
    };
    causes.iter().map(line).collect::<Vec<_>>().join("\n")
}
