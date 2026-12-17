//! Source call-instruction custody, shared by IR admission and every consumer.
//!
//! The existing `callargs_new.s_value` wire projection omits ordinary stack
//! calls and spells expanded calls `expanded`. Decode that projection here;
//! backends and optimizers consume the typed form instead of interpreting it.

use crate::tir::ops::{OpPayload, TirOp};
use crate::{OpIR, ParameterCustody};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum CallArgumentForm {
    Stack,
    Expanded,
}

impl CallArgumentForm {
    pub fn from_wire(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Stack),
            Some("expanded") => Ok(Self::Expanded),
            Some(value) => Err(format!("callargs_new carries unknown call form `{value}`")),
        }
    }

    pub const fn wire_token(self) -> Option<&'static str> {
        match self {
            Self::Stack => None,
            Self::Expanded => Some("expanded"),
        }
    }

    /// A stack call consumes the loaded callable. With expansion the
    /// caller retains it through argument assembly and releases it.
    pub const fn callable_custody(self) -> ParameterCustody {
        match self {
            Self::Stack => ParameterCustody::Transferred,
            Self::Expanded => ParameterCustody::Borrowed,
        }
    }

    pub const fn runtime_constructor(self) -> crate::runtime_fn_generated::RuntimeFn {
        use crate::runtime_fn_generated::RuntimeFn;
        match self {
            Self::Stack => RuntimeFn::CallargsNew,
            Self::Expanded => RuntimeFn::CallargsNewExpanded,
        }
    }
}

impl OpIR {
    /// Decode the custody of a `callargs_new` operation.
    pub fn call_argument_form(&self) -> Result<CallArgumentForm, String> {
        CallArgumentForm::from_wire(self.s_value.as_deref())
    }
}

impl TirOp {
    /// Decode the same fact after the operation is preserved in TIR.
    pub fn call_argument_form(&self) -> Option<CallArgumentForm> {
        match self.payload {
            OpPayload::CallArgumentForm(form) => Some(form),
            OpPayload::None if self.origin == Some(crate::OpKind::CallargsNew) => {
                Some(CallArgumentForm::Stack)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_argument_form_admission_preserves_custody_and_rejects_unknown_forms() {
        for (wire, expected) in [
            (None, CallArgumentForm::Stack),
            (Some("expanded"), CallArgumentForm::Expanded),
        ] {
            let ir = serde_json::json!({"functions": [{
                "name": "f", "params": [], "return_abi": "void",
                "ops": [{"kind": "callargs_new", "out": "builder", "s_value": wire}]
            }]});
            let admitted = <crate::SimpleIR as serde::Deserialize>::deserialize(&ir).unwrap();
            assert_eq!(
                admitted.functions[0].ops[0].call_argument_form().unwrap(),
                expected
            );
        }
        let invalid = serde_json::json!({"functions": [{
            "name": "f", "params": [], "return_abi": "void",
            "ops": [{"kind": "callargs_new", "out": "builder", "s_value": "typo"}]
        }]});
        assert!(
            <crate::SimpleIR as serde::Deserialize>::deserialize(&invalid)
                .unwrap_err()
                .to_string()
                .contains("unknown call form")
        );
    }
}
