use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use std::fmt::Write as _;

use crate::FunctionIR;

pub struct DumpIrConfig {
    pub mode: String,
    filter: Option<String>,
}

pub fn should_dump_ir(environment: &BackendEnvironment) -> Option<DumpIrConfig> {
    let raw = environment.var(BackendEnv::MOLT_DUMP_IR).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (mode, filter) = if let Some((left, right)) = trimmed.split_once(':') {
        let left_trim = left.trim();
        let right_trim = right.trim();
        let mode = if left_trim.eq_ignore_ascii_case("full") {
            "full"
        } else {
            "control"
        };
        let filter = if right_trim.is_empty() {
            None
        } else {
            Some(right_trim.to_string())
        };
        (mode.to_string(), filter)
    } else if lower == "full" || lower == "control" || lower == "1" || lower == "all" {
        let mode = if lower == "full" { "full" } else { "control" };
        (mode.to_string(), None)
    } else {
        ("control".to_string(), Some(trimmed.to_string()))
    };
    Some(DumpIrConfig { mode, filter })
}

pub fn dump_ir_matches(config: &DumpIrConfig, func_name: &str) -> bool {
    let Some(filter) = config.filter.as_ref() else {
        return true;
    };
    if filter == "1" || filter.eq_ignore_ascii_case("all") {
        return true;
    }
    func_name == filter || func_name.contains(filter)
}

pub fn dump_ir_ops(environment: &BackendEnvironment, func_ir: &FunctionIR, mode: &str) {
    let mut out = String::new();
    let full = mode.eq_ignore_ascii_case("full");
    let mut last_written = 0usize;
    for (idx, op) in func_ir.ops.iter().enumerate() {
        if !full {
            let kind = op.kind;
            let is_control = matches!(
                kind,
                molt_ir::OpKind::If
                    | molt_ir::OpKind::Else
                    | molt_ir::OpKind::EndIf
                    | molt_ir::OpKind::Phi
                    | molt_ir::OpKind::Label
                    | molt_ir::OpKind::StateLabel
                    | molt_ir::OpKind::Jump
                    | molt_ir::OpKind::BrIf
                    | molt_ir::OpKind::LoopStart
                    | molt_ir::OpKind::LoopEnd
                    | molt_ir::OpKind::LoopBreakIfTrue
                    | molt_ir::OpKind::LoopBreakIfFalse
                    | molt_ir::OpKind::LoopBreakIfException
                    | molt_ir::OpKind::LoopBreak
                    | molt_ir::OpKind::LoopContinue
                    | molt_ir::OpKind::Ret
            );
            if !is_control {
                continue;
            }
        }
        let mut detail = Vec::new();
        if let Some(out_name) = &op.out {
            detail.push(format!("out={out_name}"));
        }
        if let Some(var) = &op.var {
            detail.push(format!("var={var}"));
        }
        if let Some(args) = &op.args {
            detail.push(format!("args=[{}]", args.join(", ")));
        }
        if let Some(val) = op.value {
            detail.push(format!("value={val}"));
        }
        if let Some(val) = op.cold().f_value {
            detail.push(format!("f_value={val}"));
        }
        if let Some(val) = &op.s_value {
            detail.push(format!("s_value={val}"));
        }
        if let Some(bytes) = &op.bytes {
            detail.push(format!("bytes_len={}", bytes.len()));
        }
        let _ = writeln!(out, "{idx:04}: {:<20} {}", op.kind, detail.join(" "));
        last_written = idx;
    }
    if last_written == 0 && func_ir.ops.is_empty() {
        return;
    }
    eprintln!("IR ops for {} (mode={}):\n{}", func_ir.name, mode, out);
    if environment.enabled(BackendEnv::MOLT_DUMP_IR_FILE) {
        let sanitized = func_ir
            .name
            .chars()
            .map(|ch| match ch {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => ch,
                _ => '_',
            })
            .collect::<String>();
        let _ = environment
            .debug_artifacts()
            .write(format!("simpleir/final/{sanitized}.log"), &out);
    }
}
