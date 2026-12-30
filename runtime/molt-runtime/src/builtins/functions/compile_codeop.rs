//! `compile()` and `codeop`. `compile` is a core builtin: every runtime defines
//! it, as CPython does. The parser it uses is linked into every runtime anyway
//! (traceback expression ranges), and the import system (`zipimport`) retains
//! it, so gating it behind stdlib_ast moved every such program to the full
//! tier (HF-487). The `ast` module stays behind stdlib_ast.

use super::*;
use crate::BuiltinExc;

use rustpython_parser::{Mode as ParseMode, ParseErrorType, ast as pyast, parse as parse_python};
use std::collections::HashSet;

fn compile_error_type(error: &ParseErrorType) -> crate::BuiltinExc {
    if error.is_tab_error() {
        crate::BuiltinExc::TabError
    } else if error.is_indentation_error() {
        crate::BuiltinExc::IndentationError
    } else {
        crate::BuiltinExc::SyntaxError
    }
}

fn codeop_future_flag_for_name(name: &str) -> i64 {
    match name {
        "nested_scopes" => 0x0010,
        "generators" => 0,
        "division" => 0x20000,
        "absolute_import" => 0x40000,
        "with_statement" => 0x80000,
        "print_function" => 0x100000,
        "unicode_literals" => 0x200000,
        "barry_as_FLUFL" => 0x400000,
        "generator_stop" => 0x800000,
        "annotations" => 0x1000000,
        _ => 0,
    }
}

fn codeop_is_docstring_stmt(stmt: &pyast::Stmt) -> bool {
    match stmt {
        pyast::Stmt::Expr(node) => match node.value.as_ref() {
            pyast::Expr::Constant(expr) => matches!(expr.value, pyast::Constant::Str(_)),
            _ => false,
        },
        _ => false,
    }
}

fn codeop_future_flags_from_stmts(stmts: &[pyast::Stmt]) -> i64 {
    let mut idx = 0usize;
    if let Some(first) = stmts.first()
        && codeop_is_docstring_stmt(first)
    {
        idx = 1;
    }
    let mut out = 0i64;
    for stmt in &stmts[idx..] {
        let pyast::Stmt::ImportFrom(node) = stmt else {
            break;
        };
        let Some(module) = node.module.as_ref() else {
            break;
        };
        let level_is_zero = match node.level.as_ref() {
            None => true,
            Some(value) => value.to_u32() == 0,
        };
        if module.as_str() != "__future__" || !level_is_zero {
            break;
        }
        for alias in &node.names {
            out |= codeop_future_flag_for_name(alias.name.as_str());
        }
    }
    out
}

fn codeop_future_flags_from_parsed(parsed: &pyast::Mod) -> i64 {
    match parsed {
        pyast::Mod::Module(module) => codeop_future_flags_from_stmts(&module.body),
        pyast::Mod::Interactive(module) => codeop_future_flags_from_stmts(&module.body),
        _ => 0,
    }
}

fn codeop_stmt_is_compound(stmt: &pyast::Stmt) -> bool {
    matches!(
        stmt,
        pyast::Stmt::FunctionDef(_)
            | pyast::Stmt::AsyncFunctionDef(_)
            | pyast::Stmt::ClassDef(_)
            | pyast::Stmt::If(_)
            | pyast::Stmt::For(_)
            | pyast::Stmt::AsyncFor(_)
            | pyast::Stmt::While(_)
            | pyast::Stmt::With(_)
            | pyast::Stmt::AsyncWith(_)
            | pyast::Stmt::Try(_)
            | pyast::Stmt::TryStar(_)
            | pyast::Stmt::Match(_)
    )
}

fn codeop_source_incomplete_after_success(source: &str, mode: &str, parsed: &pyast::Mod) -> bool {
    if mode != "single" {
        return false;
    }
    if source.trim_end().ends_with(':') {
        return true;
    }
    if source.contains('\n')
        && !source.ends_with('\n')
        && let pyast::Mod::Interactive(module) = parsed
        && let Some(first) = module.body.first()
    {
        return codeop_stmt_is_compound(first);
    }
    false
}

fn codeop_source_has_missing_indented_suite(source: &str) -> bool {
    let lines: Vec<&str> = source.split('\n').collect();
    let leading_indent = |line: &str| -> usize {
        line.chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .count()
    };

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !trimmed.ends_with(':') {
            continue;
        }
        let indent = leading_indent(line);
        let mut next_idx = idx + 1;
        while next_idx < lines.len() {
            let next_line = lines[next_idx];
            let next_trimmed = next_line.trim();
            if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
                next_idx += 1;
                continue;
            }
            if leading_indent(next_line) <= indent {
                return true;
            }
            break;
        }
    }
    false
}

fn codeop_parse_error_is_incomplete(error: &ParseErrorType, source: &str) -> bool {
    let trimmed = source.trim_end();
    let trailing_backslash_newline = source.ends_with("\\\n") || source.ends_with("\\\r\n");
    match error {
        ParseErrorType::Eof => !trailing_backslash_newline,
        ParseErrorType::UnrecognizedToken(_, expected) => expected.as_deref() == Some("Indent"),
        ParseErrorType::Lexical(lex) => {
            let text = lex.to_string();
            if text.contains("unexpected EOF") {
                return true;
            }
            if text.contains("line continuation") {
                return !trailing_backslash_newline;
            }
            if text.contains("unexpected string") {
                return true;
            }
            (text.contains("expected an indented block")
                || text.contains("unindent does not match any outer indentation level"))
                && trimmed.ends_with(':')
        }
        _ => false,
    }
}

enum CodeopCompileStatus {
    Compiled {
        next_flags: i64,
    },
    Incomplete,
    Error {
        error_type: crate::BuiltinExc,
        message: String,
    },
}

fn codeop_compile_status(
    source: &str,
    filename: &str,
    mode: &str,
    flags: i64,
    incomplete_input: bool,
) -> CodeopCompileStatus {
    let parse_mode = match mode {
        "exec" => ParseMode::Module,
        "eval" => ParseMode::Expression,
        "single" => ParseMode::Interactive,
        _ => {
            return CodeopCompileStatus::Error {
                error_type: crate::BuiltinExc::ValueError,
                message: "compile() mode must be 'exec', 'eval' or 'single'".to_string(),
            };
        }
    };
    match parse_python(source, parse_mode, filename) {
        Ok(parsed) => match compile_validate_nonlocal_semantics(&parsed) {
            Ok(()) => {
                if codeop_source_has_missing_indented_suite(source) {
                    return CodeopCompileStatus::Error {
                        error_type: crate::BuiltinExc::SyntaxError,
                        message: "expected an indented block".to_string(),
                    };
                }
                if incomplete_input && codeop_source_incomplete_after_success(source, mode, &parsed)
                {
                    return CodeopCompileStatus::Incomplete;
                }
                CodeopCompileStatus::Compiled {
                    next_flags: flags | codeop_future_flags_from_parsed(&parsed),
                }
            }
            Err(message) => CodeopCompileStatus::Error {
                error_type: crate::BuiltinExc::SyntaxError,
                message,
            },
        },
        Err(err) => {
            if incomplete_input && codeop_parse_error_is_incomplete(&err.error, source) {
                CodeopCompileStatus::Incomplete
            } else {
                CodeopCompileStatus::Error {
                    error_type: compile_error_type(&err.error),
                    message: err.error.to_string(),
                }
            }
        }
    }
}

fn codeobj_from_filename_bits(_py: &crate::PyToken<'_>, filename_bits: u64) -> u64 {
    let name_ptr = alloc_string(_py, b"<module>");
    if name_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let name_bits = MoltObject::from_ptr(name_ptr).bits();
    let varnames_ptr = alloc_tuple(_py, &[]);
    if varnames_ptr.is_null() {
        dec_ref_bits(_py, name_bits);
        return MoltObject::none().bits();
    }
    let varnames_bits = MoltObject::from_ptr(varnames_ptr).bits();
    let names_ptr = alloc_tuple(_py, &[]);
    if names_ptr.is_null() {
        dec_ref_bits(_py, varnames_bits);
        dec_ref_bits(_py, name_bits);
        return MoltObject::none().bits();
    }
    let names_bits = MoltObject::from_ptr(names_ptr).bits();
    let code_ptr = alloc_code_obj(
        _py,
        crate::object::layout::CodeScopeKind::Module,
        filename_bits,
        name_bits,
        1,
        MoltObject::none().bits(),
        varnames_bits,
        names_bits,
        0,
        0,
        0,
    );
    dec_ref_bits(_py, names_bits);
    dec_ref_bits(_py, varnames_bits);
    dec_ref_bits(_py, name_bits);
    if code_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(code_ptr).bits()
    }
}

fn collect_bound_names_in_target(target: &pyast::Expr, out: &mut HashSet<String>) {
    match target {
        pyast::Expr::Name(node) => {
            out.insert(node.id.as_str().to_string());
        }
        pyast::Expr::Tuple(node) => {
            for elt in &node.elts {
                collect_bound_names_in_target(elt, out);
            }
        }
        pyast::Expr::List(node) => {
            for elt in &node.elts {
                collect_bound_names_in_target(elt, out);
            }
        }
        pyast::Expr::Starred(node) => {
            collect_bound_names_in_target(node.value.as_ref(), out);
        }
        _ => {}
    }
}

fn collect_import_binding(alias: &pyast::Alias, out: &mut HashSet<String>) {
    if let Some(asname) = alias.asname.as_ref() {
        out.insert(asname.as_str().to_string());
        return;
    }
    let raw = alias.name.as_str();
    let base = raw.split('.').next().unwrap_or(raw);
    if !base.is_empty() {
        out.insert(base.to_string());
    }
}

fn collect_arg_bindings(args: &pyast::Arguments, out: &mut HashSet<String>) {
    for arg in &args.posonlyargs {
        out.insert(arg.def.arg.as_str().to_string());
    }
    for arg in &args.args {
        out.insert(arg.def.arg.as_str().to_string());
    }
    if let Some(vararg) = args.vararg.as_ref() {
        out.insert(vararg.arg.as_str().to_string());
    }
    for arg in &args.kwonlyargs {
        out.insert(arg.def.arg.as_str().to_string());
    }
    if let Some(kwarg) = args.kwarg.as_ref() {
        out.insert(kwarg.arg.as_str().to_string());
    }
}

fn collect_function_scope_info(
    stmt: &pyast::Stmt,
    local_bindings: &mut HashSet<String>,
    nonlocal_decls: &mut HashSet<String>,
    global_decls: &mut HashSet<String>,
) {
    match stmt {
        pyast::Stmt::FunctionDef(node) => {
            local_bindings.insert(node.name.as_str().to_string());
        }
        pyast::Stmt::AsyncFunctionDef(node) => {
            local_bindings.insert(node.name.as_str().to_string());
        }
        pyast::Stmt::ClassDef(node) => {
            local_bindings.insert(node.name.as_str().to_string());
        }
        pyast::Stmt::Global(node) => {
            for name in &node.names {
                global_decls.insert(name.as_str().to_string());
            }
        }
        pyast::Stmt::Nonlocal(node) => {
            for name in &node.names {
                nonlocal_decls.insert(name.as_str().to_string());
            }
        }
        pyast::Stmt::Assign(node) => {
            for target in &node.targets {
                collect_bound_names_in_target(target, local_bindings);
            }
        }
        pyast::Stmt::AnnAssign(node) => {
            collect_bound_names_in_target(node.target.as_ref(), local_bindings);
        }
        pyast::Stmt::AugAssign(node) => {
            collect_bound_names_in_target(node.target.as_ref(), local_bindings);
        }
        pyast::Stmt::For(node) => {
            collect_bound_names_in_target(node.target.as_ref(), local_bindings);
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::AsyncFor(node) => {
            collect_bound_names_in_target(node.target.as_ref(), local_bindings);
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::With(node) => {
            for item in &node.items {
                if let Some(target) = item.optional_vars.as_ref() {
                    collect_bound_names_in_target(target.as_ref(), local_bindings);
                }
            }
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::AsyncWith(node) => {
            for item in &node.items {
                if let Some(target) = item.optional_vars.as_ref() {
                    collect_bound_names_in_target(target.as_ref(), local_bindings);
                }
            }
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::If(node) => {
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::While(node) => {
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::Try(node) => {
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for handler in &node.handlers {
                let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                if let Some(name) = handler.name.as_ref() {
                    local_bindings.insert(name.as_str().to_string());
                }
                for child in &handler.body {
                    collect_function_scope_info(
                        child,
                        local_bindings,
                        nonlocal_decls,
                        global_decls,
                    );
                }
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.finalbody {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::TryStar(node) => {
            for child in &node.body {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for handler in &node.handlers {
                let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                if let Some(name) = handler.name.as_ref() {
                    local_bindings.insert(name.as_str().to_string());
                }
                for child in &handler.body {
                    collect_function_scope_info(
                        child,
                        local_bindings,
                        nonlocal_decls,
                        global_decls,
                    );
                }
            }
            for child in &node.orelse {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
            for child in &node.finalbody {
                collect_function_scope_info(child, local_bindings, nonlocal_decls, global_decls);
            }
        }
        pyast::Stmt::Match(node) => {
            for case in &node.cases {
                for child in &case.body {
                    collect_function_scope_info(
                        child,
                        local_bindings,
                        nonlocal_decls,
                        global_decls,
                    );
                }
            }
        }
        pyast::Stmt::Import(node) => {
            for alias in &node.names {
                collect_import_binding(alias, local_bindings);
            }
        }
        pyast::Stmt::ImportFrom(node) => {
            for alias in &node.names {
                collect_import_binding(alias, local_bindings);
            }
        }
        _ => {}
    }
}

fn walk_nested_function_scopes(
    stmts: &[pyast::Stmt],
    enclosing_function_bindings: &[HashSet<String>],
) -> Result<(), String> {
    for stmt in stmts {
        match stmt {
            pyast::Stmt::FunctionDef(node) => {
                validate_function_scope(&node.args, &node.body, enclosing_function_bindings)?;
            }
            pyast::Stmt::AsyncFunctionDef(node) => {
                validate_function_scope(&node.args, &node.body, enclosing_function_bindings)?;
            }
            pyast::Stmt::ClassDef(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
            }
            pyast::Stmt::If(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
            }
            pyast::Stmt::For(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
            }
            pyast::Stmt::AsyncFor(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
            }
            pyast::Stmt::While(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
            }
            pyast::Stmt::With(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
            }
            pyast::Stmt::AsyncWith(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
            }
            pyast::Stmt::Try(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                for handler in &node.handlers {
                    let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                    walk_nested_function_scopes(&handler.body, enclosing_function_bindings)?;
                }
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.finalbody, enclosing_function_bindings)?;
            }
            pyast::Stmt::TryStar(node) => {
                walk_nested_function_scopes(&node.body, enclosing_function_bindings)?;
                for handler in &node.handlers {
                    let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                    walk_nested_function_scopes(&handler.body, enclosing_function_bindings)?;
                }
                walk_nested_function_scopes(&node.orelse, enclosing_function_bindings)?;
                walk_nested_function_scopes(&node.finalbody, enclosing_function_bindings)?;
            }
            pyast::Stmt::Match(node) => {
                for case in &node.cases {
                    walk_nested_function_scopes(&case.body, enclosing_function_bindings)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_control_flow_stmt(
    stmt: &pyast::Stmt,
    in_function: bool,
    in_loop: bool,
) -> Result<(), String> {
    fn validate_delete_target(target: &pyast::Expr) -> Result<(), String> {
        match target {
            pyast::Expr::Name(_) | pyast::Expr::Attribute(_) | pyast::Expr::Subscript(_) => Ok(()),
            pyast::Expr::Tuple(node) => {
                for elt in &node.elts {
                    validate_delete_target(elt)?;
                }
                Ok(())
            }
            pyast::Expr::List(node) => {
                for elt in &node.elts {
                    validate_delete_target(elt)?;
                }
                Ok(())
            }
            pyast::Expr::Constant(_) => Err("cannot delete literal".to_string()),
            _ => Err("cannot delete expression".to_string()),
        }
    }

    fn validate_assign_target(target: &pyast::Expr) -> Result<(), String> {
        match target {
            pyast::Expr::ListComp(_) => Err(
                "cannot assign to list comprehension here. Maybe you meant '==' instead of '='?"
                    .to_string(),
            ),
            pyast::Expr::Tuple(node) => {
                for elt in &node.elts {
                    validate_assign_target(elt)?;
                }
                Ok(())
            }
            pyast::Expr::List(node) => {
                for elt in &node.elts {
                    validate_assign_target(elt)?;
                }
                Ok(())
            }
            pyast::Expr::Starred(node) => validate_assign_target(node.value.as_ref()),
            _ => Ok(()),
        }
    }

    match stmt {
        pyast::Stmt::Return(_) => {
            if !in_function {
                return Err("'return' outside function".to_string());
            }
        }
        pyast::Stmt::Break(_) => {
            if !in_loop {
                return Err("'break' outside loop".to_string());
            }
        }
        pyast::Stmt::Continue(_) => {
            if !in_loop {
                return Err("'continue' not properly in loop".to_string());
            }
        }
        pyast::Stmt::Delete(node) => {
            for target in &node.targets {
                validate_delete_target(target)?;
            }
        }
        pyast::Stmt::Assign(node) => {
            for target in &node.targets {
                validate_assign_target(target)?;
            }
        }
        pyast::Stmt::AnnAssign(node) => {
            validate_assign_target(node.target.as_ref())?;
        }
        pyast::Stmt::AugAssign(node) => {
            validate_assign_target(node.target.as_ref())?;
        }
        pyast::Stmt::FunctionDef(node) => {
            validate_control_flow_stmts(&node.body, true, false)?;
            return Ok(());
        }
        pyast::Stmt::AsyncFunctionDef(node) => {
            validate_control_flow_stmts(&node.body, true, false)?;
            return Ok(());
        }
        pyast::Stmt::ClassDef(node) => {
            validate_control_flow_stmts(&node.body, false, false)?;
            return Ok(());
        }
        pyast::Stmt::If(node) => {
            validate_control_flow_stmts(&node.body, in_function, in_loop)?;
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::For(node) => {
            validate_control_flow_stmts(&node.body, in_function, true)?;
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::AsyncFor(node) => {
            validate_control_flow_stmts(&node.body, in_function, true)?;
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::While(node) => {
            validate_control_flow_stmts(&node.body, in_function, true)?;
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::With(node) => {
            validate_control_flow_stmts(&node.body, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::AsyncWith(node) => {
            validate_control_flow_stmts(&node.body, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::Try(node) => {
            validate_control_flow_stmts(&node.body, in_function, in_loop)?;
            for handler in &node.handlers {
                let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                validate_control_flow_stmts(&handler.body, in_function, in_loop)?;
            }
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            validate_control_flow_stmts(&node.finalbody, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::TryStar(node) => {
            validate_control_flow_stmts(&node.body, in_function, in_loop)?;
            for handler in &node.handlers {
                let pyast::ExceptHandler::ExceptHandler(handler) = handler;
                validate_control_flow_stmts(&handler.body, in_function, in_loop)?;
            }
            validate_control_flow_stmts(&node.orelse, in_function, in_loop)?;
            validate_control_flow_stmts(&node.finalbody, in_function, in_loop)?;
            return Ok(());
        }
        pyast::Stmt::Match(node) => {
            for case in &node.cases {
                validate_control_flow_stmts(&case.body, in_function, in_loop)?;
            }
            return Ok(());
        }
        _ => {}
    }
    Ok(())
}

fn validate_control_flow_stmts(
    stmts: &[pyast::Stmt],
    in_function: bool,
    in_loop: bool,
) -> Result<(), String> {
    for stmt in stmts {
        validate_control_flow_stmt(stmt, in_function, in_loop)?;
    }
    Ok(())
}

fn validate_function_scope(
    args: &pyast::Arguments,
    body: &[pyast::Stmt],
    enclosing_function_bindings: &[HashSet<String>],
) -> Result<(), String> {
    let mut local_bindings: HashSet<String> = HashSet::new();
    collect_arg_bindings(args, &mut local_bindings);
    let mut nonlocal_decls: HashSet<String> = HashSet::new();
    let mut global_decls: HashSet<String> = HashSet::new();
    for stmt in body {
        collect_function_scope_info(
            stmt,
            &mut local_bindings,
            &mut nonlocal_decls,
            &mut global_decls,
        );
    }
    for name in &nonlocal_decls {
        if global_decls.contains(name) {
            return Err(format!("name '{name}' is nonlocal and global"));
        }
        let mut found = false;
        for scope in enclosing_function_bindings.iter().rev() {
            if scope.contains(name) {
                found = true;
                break;
            }
        }
        if !found {
            return Err(format!("no binding for nonlocal '{name}' found"));
        }
    }
    for name in &nonlocal_decls {
        local_bindings.remove(name);
    }
    for name in &global_decls {
        local_bindings.remove(name);
    }
    let mut next_enclosing = enclosing_function_bindings.to_vec();
    next_enclosing.push(local_bindings);
    walk_nested_function_scopes(body, &next_enclosing)
}

fn compile_validate_nonlocal_semantics(parsed: &pyast::Mod) -> Result<(), String> {
    match parsed {
        pyast::Mod::Module(module) => {
            validate_control_flow_stmts(&module.body, false, false)?;
            walk_nested_function_scopes(&module.body, &[])
        }
        pyast::Mod::Interactive(module) => {
            validate_control_flow_stmts(&module.body, false, false)?;
            walk_nested_function_scopes(&module.body, &[])
        }
        _ => Ok(()),
    }
}

fn compile_validate_source(
    source: &str,
    filename: &str,
    mode: CompileMode,
) -> Result<(), (crate::BuiltinExc, String)> {
    let parse_mode = match mode {
        CompileMode::Exec => ParseMode::Module,
        CompileMode::Eval => ParseMode::Expression,
        CompileMode::Single => ParseMode::Interactive,
        // The parser has no start symbol for the comment of a function type.
        CompileMode::FuncType => {
            return Err((
                crate::BuiltinExc::NotImplementedError,
                "compile() mode 'func_type' is not supported".to_string(),
            ));
        }
    };
    match parse_python(source, parse_mode, filename) {
        Ok(parsed) => match compile_validate_nonlocal_semantics(&parsed) {
            Ok(()) => Ok(()),
            Err(message) => Err((crate::BuiltinExc::SyntaxError, message)),
        },
        Err(err) => Err((compile_error_type(&err.error), err.error.to_string())),
    }
}

/// CPython's `_Py_SourceAsString`: the text of a `str`, or of an object with a
/// contiguous buffer, decoded by its byte order mark and coding cookie.
fn compile_source_text(py: &PyToken<'_>, source_bits: u64) -> Option<String> {
    use crate::object::buffer_exports::ScopedBuffer;
    let null_byte = || {
        raise_exception(
            py,
            BuiltinExc::SyntaxError,
            "source code string cannot contain null bytes",
        )
    };
    let source = obj_from_bits(source_bits);
    if source
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING)
    {
        if !crate::object::ops_string::require_strict_utf8(py, source_bits) {
            return None;
        }
        let text = string_obj_to_owned(source)?;
        return if text.contains('\0') {
            null_byte()
        } else {
            Some(text)
        };
    }
    // The bytes of a `bytes` or `bytearray` subclass are its own storage. Any
    // failure of another exporter becomes the one refusal.
    let buffer = match source.as_ptr() {
        Some(ptr)
            if matches!(
                unsafe { object_type_id(ptr) },
                crate::TYPE_ID_BYTES | crate::TYPE_ID_BYTEARRAY
            ) =>
        unsafe { ScopedBuffer::physical_byte_storage(py, ptr) },
        _ => ScopedBuffer::simple(py, source_bits),
    };
    let Ok(buffer) = buffer else {
        if exception_pending(py) {
            crate::clear_exception(py);
        }
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            "compile() arg 1 must be a string, bytes or AST object",
        );
    };
    // The null byte is found before the text is decoded.
    if buffer.as_slice().contains(&0) {
        return null_byte();
    }
    match molt_stdlib_text::tokenize::decode_source(&mut buffer.as_slice().to_vec()) {
        Ok((text, _)) => Some(text),
        Err(error) => raise_exception(py, BuiltinExc::SyntaxError, &error.to_string()),
    }
}

/// CPython's `PyUnicode_FSDecoder`: a `str` as it is, and the text of `bytes`.
/// The answer is owned.
fn filename_argument(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    use crate::builtins::io::{PathFlavor, filesystem_decode, fspath_bits_with_flavor};
    let (path, flavor) = fspath_bits_with_flavor(py, bits).ok()?;
    let owner = crate::PtrDropGuard::new(py, obj_from_bits(path).as_ptr()?);
    let (name, text) = if flavor == PathFlavor::Str {
        let ptr = obj_from_bits(path).as_ptr()?;
        let text =
            unsafe { std::slice::from_raw_parts(crate::string_bytes(ptr), crate::string_len(ptr)) };
        inc_ref_bits(py, path);
        (path, text.to_vec())
    } else {
        let ptr = obj_from_bits(path).as_ptr()?;
        let raw =
            unsafe { std::slice::from_raw_parts(crate::bytes_data(ptr), crate::bytes_len(ptr)) };
        let text = filesystem_decode(py, raw).ok()?;
        let name = alloc_string(py, &text);
        if name.is_null() {
            return None;
        }
        (MoltObject::from_ptr(name).bits(), text)
    };
    drop(owner);
    if text.contains(&0) {
        dec_ref_bits(py, name);
        return raise_exception(py, BuiltinExc::ValueError, "embedded null character");
    }
    Some(name)
}

/// The start symbol that the `mode` argument of `compile()` names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompileMode {
    Exec,
    Eval,
    Single,
    FuncType,
}

const PYCF_ONLY_AST: i32 = 0x400;

/// The bits that `compile()` accepts in `flags`: the future features, the old
/// `nested_scopes` bit and the `PyCF_*` options.
fn compile_flags_mask(py: &PyToken<'_>) -> i32 {
    const FUTURE_FEATURES: i32 = 0x1fe_0000;
    const NESTED_SCOPES: i32 = 0x10;
    const OPTIONS: i32 = 0x7600;
    const OPTIMIZED_AST: i32 = 0x8000;
    let mask = FUTURE_FEATURES | NESTED_SCOPES | OPTIONS;
    if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
        mask | OPTIMIZED_AST
    } else {
        mask
    }
}

/// The checks of `builtin_compile_impl` before it reads the source.
///
/// `module` names the module for syntax warnings, which `compile` does not give.
fn compile_mode(
    py: &PyToken<'_>,
    flags: i32,
    optimize: i32,
    module: u64,
    mode: &str,
) -> Option<CompileMode> {
    let tree = flags & PYCF_ONLY_AST != 0;
    let refusal = if flags & !compile_flags_mask(py) != 0 {
        "compile(): unrecognised flags"
    } else if !(-1..=2).contains(&optimize) {
        "compile(): invalid optimize value"
    } else if !obj_from_bits(module).is_none()
        && unsafe { crate::object::ops_format::with_string_bytes(obj_from_bits(module), |_| ()) }
            .is_none()
    {
        let label = "compile() argument 'module'";
        crate::object::ops_string::bad_argument(py, label, "str or None", module);
        return None;
    } else {
        match mode {
            "exec" => return Some(CompileMode::Exec),
            "eval" => return Some(CompileMode::Eval),
            "single" => return Some(CompileMode::Single),
            "func_type" if tree => return Some(CompileMode::FuncType),
            "func_type" => "compile() mode 'func_type' requires flag PyCF_ONLY_AST",
            _ if tree => "compile() mode must be 'exec', 'eval', 'single' or 'func_type'",
            _ => "compile() mode must be 'exec', 'eval' or 'single'",
        }
    };
    raise_exception(py, BuiltinExc::ValueError, refusal)
}

#[allow(clippy::too_many_arguments, reason = "compiler/runtime call ABI")]
pub(crate) fn molt_compile_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    source_bits: u64,
    filename_bits: u64,
    mode_bits: u64,
    flags_bits: u64,
    dont_inherit_bits: u64,
    optimize_bits: u64,
    module_bits: u64,
    feature_version_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        use crate::builtins::numbers::index_c_int_from_obj;
        // Each argument converts in the order of the signature. Then the range
        // checks run, and the source comes last.
        let Some(filename) = filename_argument(_py, filename_bits) else {
            return MoltObject::none().bits();
        };
        let filename_ptr = obj_from_bits(filename).as_ptr().expect("a str");
        let _filename = crate::PtrDropGuard::new(_py, filename_ptr);
        let Some(mode) = crate::object::ops_string::utf8_argument(
            _py,
            mode_bits,
            "compile() argument 'mode'",
            "str",
        ) else {
            return MoltObject::none().bits();
        };
        let Some(flags) = index_c_int_from_obj(_py, flags_bits) else {
            return MoltObject::none().bits();
        };
        is_truthy(_py, obj_from_bits(dont_inherit_bits));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(optimize) = index_c_int_from_obj(_py, optimize_bits) else {
            return MoltObject::none().bits();
        };
        // `_feature_version` acts only with the flag for an AST.
        if index_c_int_from_obj(_py, feature_version_bits).is_none() {
            return MoltObject::none().bits();
        }
        let Some(mode) = compile_mode(_py, flags, optimize, module_bits, &mode) else {
            return MoltObject::none().bits();
        };
        let Some(source) = compile_source_text(_py, source_bits) else {
            return MoltObject::none().bits();
        };
        let name = unsafe {
            std::slice::from_raw_parts(
                crate::string_bytes(filename_ptr),
                crate::string_len(filename_ptr),
            )
        };
        let name = String::from_utf8_lossy(name);
        if let Err((error_type, message)) = compile_validate_source(&source, &name, mode) {
            return raise_exception::<_>(_py, error_type, &message);
        }
        codeobj_from_filename_bits(_py, filename)
    })
}

pub(crate) fn molt_codeop_compile_attached_body(
    _py: &crate::PyToken<'_>,
    source_bits: u64,
    filename_bits: u64,
    mode_bits: u64,
    flags_bits: u64,
    incomplete_input_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let source = match compile_source_text(_py, source_bits) {
            Some(value) => value,
            None => return MoltObject::none().bits(),
        };
        let filename = match string_obj_to_owned(obj_from_bits(filename_bits)) {
            Some(value) => value,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "compile() arg 2 must be a string",
                );
            }
        };
        let mode = match string_obj_to_owned(obj_from_bits(mode_bits)) {
            Some(value) => value,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "compile() arg 3 must be a string",
                );
            }
        };
        let Some(flags) = to_i64(obj_from_bits(flags_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "compile() arg 4 must be int");
        };
        let incomplete_input = is_truthy(_py, obj_from_bits(incomplete_input_bits));
        match codeop_compile_status(&source, &filename, &mode, flags, incomplete_input) {
            CodeopCompileStatus::Compiled { next_flags } => {
                let code_bits = codeobj_from_filename_bits(_py, filename_bits);
                if obj_from_bits(code_bits).is_none() {
                    return MoltObject::none().bits();
                }
                let flags_out_bits = MoltObject::from_int(next_flags).bits();
                let result_ptr = alloc_tuple(_py, &[code_bits, flags_out_bits]);
                dec_ref_bits(_py, code_bits);
                if result_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                MoltObject::from_ptr(result_ptr).bits()
            }
            CodeopCompileStatus::Incomplete => {
                raise_exception::<_>(_py, BuiltinExc::SyntaxError, "incomplete input")
            }
            CodeopCompileStatus::Error {
                error_type,
                message,
            } => raise_exception::<_>(_py, error_type, &message),
        }
    })
}

pub(crate) fn molt_codeop_compile_command_attached_body(
    _py: &crate::PyToken<'_>,
    source_bits: u64,
    filename_bits: u64,
    mode_bits: u64,
    flags_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let mut source = match compile_source_text(_py, source_bits) {
            Some(value) => value,
            None => return MoltObject::none().bits(),
        };
        let filename = match string_obj_to_owned(obj_from_bits(filename_bits)) {
            Some(value) => value,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "compile() arg 2 must be a string",
                );
            }
        };
        let mode = match string_obj_to_owned(obj_from_bits(mode_bits)) {
            Some(value) => value,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "compile() arg 3 must be a string",
                );
            }
        };
        let Some(flags) = to_i64(obj_from_bits(flags_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "compile() arg 4 must be int");
        };

        let mut only_blank_or_comment = true;
        for line in source.split('\n') {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                only_blank_or_comment = false;
                break;
            }
        }
        if only_blank_or_comment && mode != "eval" {
            source = "pass".to_string();
        }
        if codeop_source_has_missing_indented_suite(&source) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::SyntaxError,
                "expected an indented block",
            );
        }

        match codeop_compile_status(&source, &filename, &mode, flags, true) {
            CodeopCompileStatus::Compiled { next_flags } => {
                let code_bits = codeobj_from_filename_bits(_py, filename_bits);
                if obj_from_bits(code_bits).is_none() {
                    return MoltObject::none().bits();
                }
                let flags_out_bits = MoltObject::from_int(next_flags).bits();
                let result_ptr = alloc_tuple(_py, &[code_bits, flags_out_bits]);
                dec_ref_bits(_py, code_bits);
                if result_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(result_ptr).bits();
            }
            CodeopCompileStatus::Incomplete => {}
            CodeopCompileStatus::Error {
                error_type,
                message,
            } => {
                if error_type != crate::BuiltinExc::SyntaxError {
                    return raise_exception::<_>(_py, error_type, &message);
                }
            }
        }

        let source_newline = format!("{source}\n");
        match codeop_compile_status(&source_newline, &filename, &mode, flags, true) {
            CodeopCompileStatus::Compiled { .. } | CodeopCompileStatus::Incomplete => {
                let flags_out_bits = MoltObject::from_int(flags).bits();
                let result_ptr = alloc_tuple(_py, &[MoltObject::none().bits(), flags_out_bits]);
                if result_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(result_ptr).bits();
            }
            CodeopCompileStatus::Error {
                error_type: crate::BuiltinExc::SyntaxError,
                ..
            } => {}
            CodeopCompileStatus::Error {
                error_type,
                message,
            } => return raise_exception::<_>(_py, error_type, &message),
        }

        match codeop_compile_status(&source, &filename, &mode, flags, false) {
            CodeopCompileStatus::Compiled { next_flags } => {
                let code_bits = codeobj_from_filename_bits(_py, filename_bits);
                if obj_from_bits(code_bits).is_none() {
                    return MoltObject::none().bits();
                }
                let flags_out_bits = MoltObject::from_int(next_flags).bits();
                let result_ptr = alloc_tuple(_py, &[code_bits, flags_out_bits]);
                dec_ref_bits(_py, code_bits);
                if result_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                MoltObject::from_ptr(result_ptr).bits()
            }
            CodeopCompileStatus::Incomplete => {
                raise_exception::<_>(_py, BuiltinExc::SyntaxError, "incomplete input")
            }
            CodeopCompileStatus::Error {
                error_type,
                message,
            } => raise_exception::<_>(_py, error_type, &message),
        }
    })
}

include!("../../attached_exports_generated/builtins/functions/compile_codeop.rs");

#[cfg(test)]
mod code_object_ownership_tests {
    use super::codeobj_from_filename_bits;
    use crate::object::header_from_obj_ptr;
    use crate::object::layout::code_set_signature_bits;
    use crate::{
        alloc_bytes, alloc_string, alloc_tuple, dec_ref_bits, function_set_code_bits, inc_ref_bits,
        obj_from_bits,
    };
    use molt_obj_model::MoltObject;

    unsafe fn ref_count(ptr: *mut u8) -> u32 {
        unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() }
    }

    extern "C" fn owned_code_callable(__context: u64) -> u64 {
        let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

        MoltObject::none().bits()
    }

    #[test]
    fn codeobj_from_filename_balances_temporary_name_reference() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let filename_ptr = alloc_string(_py, b"<codeobj-helper-test>");
            assert_eq!(unsafe { ref_count(filename_ptr) }, 1);
            let filename_bits = MoltObject::from_ptr(filename_ptr).bits();

            let code_bits = codeobj_from_filename_bits(_py, filename_bits);
            let code_ptr = obj_from_bits(code_bits).as_ptr().unwrap();
            let name_bits = unsafe { crate::code_name_bits(code_ptr) };
            let name_ptr = obj_from_bits(name_bits).as_ptr().unwrap();

            assert_eq!(unsafe { ref_count(filename_ptr) }, 2);
            assert_eq!(unsafe { ref_count(name_ptr) }, 1);

            dec_ref_bits(_py, code_bits);
            assert_eq!(unsafe { ref_count(filename_ptr) }, 1);
            dec_ref_bits(_py, filename_bits);
        })
    }

    #[test]
    fn alloc_code_obj_owns_and_releases_metadata_once() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let filename_ptr = alloc_string(_py, b"<constructor-test>");
            let name_ptr = alloc_string(_py, b"<constructor-test-name>");
            let linetable_ptr = alloc_bytes(_py, b"constructor-test-linetable");
            let varname_ptr = alloc_string(_py, b"constructor_test_varname");
            let varname_bits = MoltObject::from_ptr(varname_ptr).bits();
            let varnames_ptr = alloc_tuple(_py, &[varname_bits]);
            dec_ref_bits(_py, varname_bits);
            let referenced_name_ptr = alloc_string(_py, b"constructor_test_name");
            let referenced_name_bits = MoltObject::from_ptr(referenced_name_ptr).bits();
            let names_ptr = alloc_tuple(_py, &[referenced_name_bits]);
            dec_ref_bits(_py, referenced_name_bits);
            let filename_bits = MoltObject::from_ptr(filename_ptr).bits();
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let linetable_bits = MoltObject::from_ptr(linetable_ptr).bits();
            let varnames_bits = MoltObject::from_ptr(varnames_ptr).bits();
            let names_bits = MoltObject::from_ptr(names_ptr).bits();

            for bits in [
                filename_bits,
                name_bits,
                linetable_bits,
                varnames_bits,
                names_bits,
            ] {
                inc_ref_bits(_py, bits);
            }

            let code_ptr = crate::alloc_code_obj(
                _py,
                crate::object::layout::CodeScopeKind::Function,
                filename_bits,
                name_bits,
                17,
                linetable_bits,
                varnames_bits,
                names_bits,
                0,
                0,
                0,
            );
            let code_bits = MoltObject::from_ptr(code_ptr).bits();
            for bits in [
                filename_bits,
                name_bits,
                linetable_bits,
                varnames_bits,
                names_bits,
            ] {
                dec_ref_bits(_py, bits);
            }

            assert_eq!(unsafe { ref_count(filename_ptr) }, 2);
            assert_eq!(unsafe { ref_count(name_ptr) }, 2);
            assert_eq!(unsafe { ref_count(linetable_ptr) }, 2);
            assert_eq!(unsafe { ref_count(varnames_ptr) }, 2);
            assert_eq!(unsafe { ref_count(names_ptr) }, 2);

            dec_ref_bits(_py, code_bits);

            assert_eq!(unsafe { ref_count(filename_ptr) }, 1);
            assert_eq!(unsafe { ref_count(name_ptr) }, 1);
            assert_eq!(unsafe { ref_count(linetable_ptr) }, 1);
            assert_eq!(unsafe { ref_count(varnames_ptr) }, 1);
            assert_eq!(unsafe { ref_count(names_ptr) }, 1);

            for bits in [
                filename_bits,
                name_bits,
                linetable_bits,
                varnames_bits,
                names_bits,
            ] {
                dec_ref_bits(_py, bits);
            }
        })
    }

    #[test]
    fn code_signature_metadata_is_owned_by_code_object() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let filename_ptr = alloc_string(_py, b"<signature-code-test>");
            let name_ptr = alloc_string(_py, b"<signature-code-test-name>");
            let filename_bits = MoltObject::from_ptr(filename_ptr).bits();
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let empty_varnames_ptr = alloc_tuple(_py, &[]);
            let empty_names_ptr = alloc_tuple(_py, &[]);
            let empty_varnames_bits = MoltObject::from_ptr(empty_varnames_ptr).bits();
            let empty_names_bits = MoltObject::from_ptr(empty_names_ptr).bits();
            let code_ptr = crate::alloc_code_obj(
                _py,
                crate::object::layout::CodeScopeKind::Function,
                filename_bits,
                name_bits,
                31,
                MoltObject::none().bits(),
                empty_varnames_bits,
                empty_names_bits,
                0,
                0,
                0,
            );
            dec_ref_bits(_py, empty_names_bits);
            dec_ref_bits(_py, empty_varnames_bits);
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, filename_bits);

            let arg_name_ptr = alloc_string(_py, b"value");
            let kwonly_name_ptr = alloc_string(_py, b"limit");
            let arg_name_bits = MoltObject::from_ptr(arg_name_ptr).bits();
            let kwonly_name_bits = MoltObject::from_ptr(kwonly_name_ptr).bits();
            let arg_names_ptr = alloc_tuple(_py, &[arg_name_bits]);
            let kwonly_names_ptr = alloc_tuple(_py, &[kwonly_name_bits]);
            // Avoid the immortal short-string canonical cache: this test owns
            // and measures ordinary mortal reference transitions.
            let vararg_marker_ptr = alloc_string(_py, b"vararg-marker-unique-for-code-signature");
            let varkw_marker_ptr = alloc_string(_py, b"varkw-marker-unique-for-code-signature");
            let arg_names_bits = MoltObject::from_ptr(arg_names_ptr).bits();
            let kwonly_names_bits = MoltObject::from_ptr(kwonly_names_ptr).bits();
            let vararg_marker_bits = MoltObject::from_ptr(vararg_marker_ptr).bits();
            let varkw_marker_bits = MoltObject::from_ptr(varkw_marker_ptr).bits();

            unsafe {
                code_set_signature_bits(
                    _py,
                    code_ptr,
                    arg_names_bits,
                    MoltObject::from_int(1).bits(),
                    kwonly_names_bits,
                    vararg_marker_bits,
                    varkw_marker_bits,
                )
                .expect("valid owned signature");
            }

            assert_eq!(unsafe { ref_count(arg_names_ptr) }, 2);
            assert_eq!(unsafe { ref_count(kwonly_names_ptr) }, 2);
            assert_eq!(unsafe { ref_count(vararg_marker_ptr) }, 2);
            assert_eq!(unsafe { ref_count(varkw_marker_ptr) }, 2);

            let code_bits = MoltObject::from_ptr(code_ptr).bits();
            dec_ref_bits(_py, code_bits);

            assert_eq!(unsafe { ref_count(arg_names_ptr) }, 1);
            assert_eq!(unsafe { ref_count(kwonly_names_ptr) }, 1);
            assert_eq!(unsafe { ref_count(vararg_marker_ptr) }, 1);
            assert_eq!(unsafe { ref_count(varkw_marker_ptr) }, 1);

            dec_ref_bits(_py, arg_names_bits);
            dec_ref_bits(_py, kwonly_names_bits);
            dec_ref_bits(_py, vararg_marker_bits);
            dec_ref_bits(_py, varkw_marker_bits);
            dec_ref_bits(_py, arg_name_bits);
            dec_ref_bits(_py, kwonly_name_bits);
        })
    }

    #[test]
    fn molt_function_get_code_returns_owned_reference() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            // Code attachment requires genuine callable provenance. Use the
            // canonical address authority for native and wasm function tables.
            let func_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                _py,
                test_fn_ref!(owned_code_callable),
                0,
            );
            let func_bits = MoltObject::from_ptr(func_ptr).bits();
            let filename_ptr = alloc_string(_py, b"<function-code-test>");
            let name_ptr = alloc_string(_py, b"<function-code-test-name>");
            let filename_bits = MoltObject::from_ptr(filename_ptr).bits();
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let empty_tuple_ptr = alloc_tuple(_py, &[]);
            let empty_tuple_bits = MoltObject::from_ptr(empty_tuple_ptr).bits();
            let code_ptr = crate::alloc_code_obj(
                _py,
                crate::object::layout::CodeScopeKind::Function,
                filename_bits,
                name_bits,
                23,
                MoltObject::none().bits(),
                empty_tuple_bits,
                empty_tuple_bits,
                0,
                0,
                0,
            );
            dec_ref_bits(_py, empty_tuple_bits);
            dec_ref_bits(_py, filename_bits);
            dec_ref_bits(_py, name_bits);
            let code_bits = MoltObject::from_ptr(code_ptr).bits();

            assert!(unsafe { function_set_code_bits(_py, func_ptr, code_bits) });
            dec_ref_bits(_py, code_bits);
            assert_eq!(unsafe { ref_count(code_ptr) }, 1);

            let returned_bits = super::molt_function_get_code_attached_body(_py, func_bits);
            assert_eq!(returned_bits, code_bits);
            assert_eq!(unsafe { ref_count(code_ptr) }, 2);
            dec_ref_bits(_py, returned_bits);
            assert_eq!(unsafe { ref_count(code_ptr) }, 1);

            dec_ref_bits(_py, func_bits);
        })
    }
}
