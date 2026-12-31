//! Why code generation gave no object: each cause, on the wire.

use molt_backend::NativeApplicationError;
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
}

/// Each cause of `error`. The match is closed, so a new cause of the code
/// generator needs its wire form here.
pub(super) fn causes(error: &NativeApplicationError) -> Vec<CodegenCause> {
    vec![match error {
        NativeApplicationError::FunctionReferences(error) => {
            CodegenCause::Reference(error.to_string())
        }
        NativeApplicationError::Admission(row) => CodegenCause::Operation {
            function: row.function.clone(),
            operation: row.op_index,
            message: row.shape.to_string(),
        },
        NativeApplicationError::FinalProgram(error) => CodegenCause::FinalProgram(error.clone()),
    }]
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
    };
    causes.iter().map(line).collect::<Vec<_>>().join("\n")
}
