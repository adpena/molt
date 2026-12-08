//! One compiler stage-audit switch for passes and backends.
//!
//! `MOLT_STAGE_AUDIT` names the outermost stage to audit, and every stage it
//! contains is audited too: `wasm` audits WASM planning and emission, the TIR
//! module pipeline and drop insertion; `module` audits the last two; `drop`
//! audits drop insertion alone.

use crate::backend_environment::{BackendEnv, BackendEnvironment};

/// The audited compiler stages, innermost first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuditStage {
    /// Drop insertion inside each function.
    Drop,
    /// The TIR module pipeline.
    Module,
    /// WASM planning and emission.
    Wasm,
}

impl AuditStage {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "drop" => Some(Self::Drop),
            "module" => Some(Self::Module),
            "wasm" => Some(Self::Wasm),
            _ => None,
        }
    }
}

/// Admit the diagnostic selection once for this compiler environment.
pub(crate) fn select(environment: &BackendEnvironment) -> Option<AuditStage> {
    let raw = environment.get(BackendEnv::MOLT_STAGE_AUDIT)?.trim();
    if raw.is_empty() {
        return None;
    }
    let selection = AuditStage::parse(raw);
    if selection.is_none() {
        eprintln!("molt: MOLT_STAGE_AUDIT={raw:?} names no stage; use drop, module or wasm");
    }
    selection
}

#[cfg(test)]
mod tests {
    use super::AuditStage;

    #[test]
    fn a_selected_stage_audits_the_stages_it_contains() {
        let selected = AuditStage::parse(" module ").expect("module is a stage");
        assert!(AuditStage::Drop <= selected);
        assert!(AuditStage::Module <= selected);
        assert!(AuditStage::Wasm > selected);
        assert_eq!(AuditStage::parse("1"), None);
    }
}
