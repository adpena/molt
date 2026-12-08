use std::collections::BTreeSet;

use crate::backend_environment::{BackendEnv, BackendEnvironment};

const STDLIB_MODULES_ENV: &str = BackendEnv::MOLT_STDLIB_MODULES.name();

/// Dotted module names from a request. These spellings are consumed at
/// admission and are never used as keys in partitioning or graph traversal.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StdlibModules {
    names: Vec<String>,
}

impl StdlibModules {
    pub fn from_wire_names(mut names: Vec<String>) -> Self {
        names.sort_unstable();
        names.dedup();
        Self { names }
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

#[derive(Debug)]
pub enum StdlibModulesError {
    Json(serde_json::Error),
    EmptyName(usize),
    InvalidName(usize, String),
    DuplicateName(usize, String),
    Environment(std::env::VarError),
}

impl std::fmt::Display for StdlibModulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(error) => write!(
                f,
                "{STDLIB_MODULES_ENV} must be a JSON array of strings: {error}"
            ),
            Self::EmptyName(index) => write!(f, "{STDLIB_MODULES_ENV}[{index}] must not be empty"),
            Self::InvalidName(index, name) => write!(
                f,
                "{STDLIB_MODULES_ENV}[{index}] is not a dotted module name: {name:?}"
            ),
            Self::DuplicateName(index, name) => write!(
                f,
                "{STDLIB_MODULES_ENV}[{index}] duplicates module {name:?}"
            ),
            Self::Environment(error) => {
                write!(f, "{STDLIB_MODULES_ENV} is not valid UTF-8: {error}")
            }
        }
    }
}

impl std::error::Error for StdlibModulesError {}

pub fn parse_stdlib_modules(raw: &str) -> Result<StdlibModules, StdlibModulesError> {
    let names: Vec<String> = serde_json::from_str(raw).map_err(StdlibModulesError::Json)?;
    let invalid = names.iter().enumerate().find_map(|(index, name)| {
        if name.is_empty() {
            Some((index, StdlibModulesError::EmptyName(index)))
        } else if name.split('.').any(str::is_empty) || name.contains('\0') {
            Some((index, StdlibModulesError::InvalidName(index, name.clone())))
        } else {
            None
        }
    });
    let limit = invalid.as_ref().map_or(names.len(), |(index, _)| *index);
    let mut ordered: Vec<_> = names
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(index, name)| (name, index))
        .collect();
    ordered.sort_unstable();
    if let Some((name, index)) = ordered
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0)
        .map(|pair| &pair[1])
        .min_by_key(|(_, index)| *index)
    {
        return Err(StdlibModulesError::DuplicateName(*index, name.clone()));
    }
    if let Some((_, error)) = invalid {
        return Err(error);
    }
    Ok(StdlibModules {
        names: ordered.into_iter().map(|(name, _)| name).collect(),
    })
}

pub fn stdlib_modules_from_env(
    environment: &BackendEnvironment,
) -> Result<Option<StdlibModules>, StdlibModulesError> {
    match environment.var(BackendEnv::MOLT_STDLIB_MODULES) {
        Ok(raw) => parse_stdlib_modules(&raw).map(Some),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(StdlibModulesError::Environment(error)),
    }
}

#[cfg(feature = "native-backend")]
pub fn stdlib_modules_from_env_or_panic(environment: &BackendEnvironment) -> Option<StdlibModules> {
    stdlib_modules_from_env(environment).unwrap_or_else(|err| panic!("{err}"))
}

/// Bind module ownership to the admitted function table. Names belong to
/// the source record, never to a convention in the function's linkage name.
/// An absent explicit library list includes every named, non-entry module.
pub fn bind_stdlib_functions<'a>(
    modules: impl IntoIterator<Item = Option<&'a str>>,
    entry_module: &str,
    stdlib: Option<&StdlibModules>,
) -> crate::FunctionSet {
    modules
        .into_iter()
        .enumerate()
        .filter_map(|(index, module)| {
            let module = module?;
            (module != entry_module
                && module != "__main__"
                && stdlib.is_none_or(|stdlib| {
                    stdlib
                        .names
                        .binary_search_by_key(&module, String::as_str)
                        .is_ok()
                }))
            .then(|| crate::FunctionId::from_index(index))
        })
        .collect()
}

/// Move `ir.functions` into user-owned and stdlib halves.
///
/// A symbol names one (module, local) pair, so every definition of a name has
/// the same owner and lands on the same side. The stdlib half keeps the first
/// definition of each name: the shared stdlib object defines each symbol
/// exactly once.
pub fn partition_user_owned_functions(
    ir: &mut crate::ir::SimpleIR,
    stdlib: &crate::FunctionSet,
) -> (Vec<crate::ir::FunctionIR>, Vec<crate::ir::FunctionIR>) {
    let (user, stdlib, _) = partition_user_owned_functions_with(ir, stdlib, |_, _| {});
    (user, stdlib)
}

/// Report each retained row's source ID and ownership in projection order
/// before remapping references and appending external declarations. The set
/// holds the user half's extern rows that declare a stdlib-half body.
pub fn partition_user_owned_functions_with(
    ir: &mut crate::ir::SimpleIR,
    stdlib: &crate::FunctionSet,
    mut retained_source: impl FnMut(crate::FunctionId, bool),
) -> (
    Vec<crate::ir::FunctionIR>,
    Vec<crate::ir::FunctionIR>,
    crate::FunctionSet,
) {
    use crate::function_table::{FunctionId, project_document, remap_function_ids};
    let user_names: BTreeSet<String> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(index, _)| !stdlib.contains(FunctionId::from_index(*index)))
        .map(|(_, function)| function.name.clone())
        .collect();
    let mut functions = std::mem::take(&mut ir.functions);
    // A repeated stdlib symbol keeps its first body; its callers move there.
    let mut first: std::collections::BTreeMap<String, FunctionId> = Default::default();
    let mut alias = Vec::with_capacity(functions.len());
    let mut duplicate = vec![false; functions.len()];
    for (index, function) in functions.iter().enumerate() {
        let id = FunctionId::from_index(index);
        if user_names.contains(&function.name) {
            alias.push(Some(id));
            continue;
        }
        let canonical = *first.entry(function.name.clone()).or_insert(id);
        duplicate[index] = canonical != id;
        alias.push(Some(canonical));
    }
    remap_function_ids(&mut functions, &alias);
    let declarations: Vec<crate::ir::FunctionIR> = functions
        .iter()
        .map(|function| {
            function
                .extern_declaration()
                .unwrap_or_else(|error| panic!("invalid partition declaration: {error}"))
        })
        .collect();
    let mut user = Vec::new();
    let mut stdlib = Vec::new();
    for (index, function) in functions.into_iter().enumerate() {
        let id = FunctionId::from_index(index);
        if user_names.contains(&function.name) {
            retained_source(id, true);
            user.push((id, function));
        } else if !duplicate[index] {
            retained_source(id, false);
            stdlib.push((id, function));
        }
    }
    // Each side becomes a document of its own: references to the other
    // side are extern rows (HF-847 slice 1, C2).
    let mut stdlib_body = vec![false; declarations.len()];
    for (id, function) in &stdlib {
        stdlib_body[id.index()] = !function.is_extern;
    }
    let bodies = user.len();
    let mut covered = crate::FunctionSet::with_capacity(bodies);
    let mut externs = 0;
    let user = project_document(user, |old| {
        if stdlib_body[old.index()] {
            covered.insert(FunctionId::from_index(bodies + externs));
        }
        externs += 1;
        declarations[old.index()].clone()
    });
    let stdlib = project_document(stdlib, |old| declarations[old.index()].clone());
    (user, stdlib, covered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(name: &str, module: Option<&str>, params: &[&str]) -> crate::ir::FunctionIR {
        crate::ir::FunctionIR {
            name: name.to_string(),
            module: module.map(str::to_string),
            params: params.iter().map(|param| param.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn partition_user_owned_functions_moves_every_function_once() {
        let mut ir = crate::ir::SimpleIR {
            functions: vec![
                function("py.app.main", Some("app"), &[]),
                function("py.json.dumps", Some("json"), &["first"]),
                function("py.app.main", Some("app"), &["again"]),
                function("py.json.dumps", Some("json"), &["second"]),
                function("py.os.path", Some("os"), &[]),
            ],
            profile: None,
        };

        let ownership = bind_stdlib_functions(
            ir.functions
                .iter()
                .map(|function| function.module.as_deref()),
            "app",
            None,
        );
        let (user, stdlib) = partition_user_owned_functions(&mut ir, &ownership);

        assert!(ir.functions.is_empty());
        let user: Vec<_> = user
            .iter()
            .map(|f| (f.name.as_str(), f.params.clone()))
            .collect();
        assert_eq!(
            user,
            [
                ("py.app.main", vec![]),
                ("py.app.main", vec!["again".to_string()]),
            ]
        );
        let stdlib: Vec<_> = stdlib
            .iter()
            .map(|f| (f.name.as_str(), f.params.clone()))
            .collect();
        assert_eq!(
            stdlib,
            [
                ("py.json.dumps", vec!["first".to_string()]),
                ("py.os.path", vec![]),
            ]
        );
    }

    #[test]
    fn parse_stdlib_modules_accepts_sorted_set_authority() {
        let parsed = parse_stdlib_modules(r#"["sys","json.decoder"]"#).expect("valid modules");

        assert_eq!(
            parsed.names,
            ["json.decoder".to_string(), "sys".to_string()]
        );
    }

    #[test]
    fn parse_stdlib_modules_rejects_malformed_json() {
        let err = parse_stdlib_modules("not-json")
            .expect_err("invalid modules")
            .to_string();

        assert!(err.contains("MOLT_STDLIB_MODULES must be a JSON array of strings"));
    }

    #[test]
    fn parse_stdlib_modules_rejects_empty_module() {
        let err = parse_stdlib_modules(r#"["sys",""]"#)
            .expect_err("empty module")
            .to_string();

        assert_eq!(err, "MOLT_STDLIB_MODULES[1] must not be empty");
    }

    #[test]
    fn parse_stdlib_modules_rejects_duplicate_module() {
        let err = parse_stdlib_modules(r#"["sys","sys"]"#)
            .expect_err("duplicate module")
            .to_string();

        assert_eq!(err, r#"MOLT_STDLIB_MODULES[1] duplicates module "sys""#);
    }

    #[test]
    fn parse_stdlib_modules_rejects_empty_component() {
        let err = parse_stdlib_modules(r#"["json..decoder"]"#)
            .expect_err("bad module")
            .to_string();

        assert_eq!(
            err,
            r#"MOLT_STDLIB_MODULES[0] is not a dotted module name: "json..decoder""#
        );
    }

    #[test]
    fn ownership_reads_the_function_module_never_its_symbol() {
        let stdlib = StdlibModules::from_wire_names(vec!["json".into(), "sys".into()]);
        for (name, module, expected) in [
            // A symbol that spells a stdlib module still belongs to its record's module.
            ("py.json.encode", Some("app"), true),
            ("py.app.work", Some("json"), false),
            ("molt_host_init", None, true),
            ("pyinit.json", Some("json"), false),
            ("pyinit.app", Some("app"), true),
            ("pyinit.__main__", Some("__main__"), true),
            ("py.jsonish.work", Some("jsonish"), true),
        ] {
            let row = function(name, module, &[]);
            let bound = bind_stdlib_functions([row.module.as_deref()], "app", Some(&stdlib));
            assert_eq!(!bound.contains(crate::FunctionId(0)), expected, "{name}");
        }
        let bound = bind_stdlib_functions([Some("jsonish")], "app", None);
        assert!(bound.contains(crate::FunctionId(0)));
    }
}
