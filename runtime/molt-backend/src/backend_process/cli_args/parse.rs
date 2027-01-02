use std::io;

#[cfg(feature = "native-backend")]
use super::model::NativeTargetOptions;
use super::model::{
    BackendCommand, BackendCompileArgs, BackendTarget, FactGraphCliRequest, ImageInput,
};

/// Every option the backend accepts. Each may appear once, in any order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendOption {
    Features,
    CaptureOrigin,
    EmissionScope,
    Daemon,
    Socket,
    Stdio,
    Corpus,
    Build,
    Library,
    Image,
    NativeBatchJobFile,
    ExpectedWorkerImage,
    Target,
    Output,
    IrFile,
    FactGraphOutput,
    FactGraphFunction,
    TargetTriple,
    NativeOutputKind,
    PrepareJit,
}

impl BackendOption {
    const OPTIONS: &'static [Self] = &[
        Self::Features,
        Self::CaptureOrigin,
        Self::EmissionScope,
        Self::Daemon,
        Self::Socket,
        Self::Stdio,
        Self::Corpus,
        Self::Build,
        Self::Library,
        Self::Image,
        Self::NativeBatchJobFile,
        Self::ExpectedWorkerImage,
        Self::Target,
        Self::Output,
        Self::IrFile,
        Self::FactGraphOutput,
        Self::FactGraphFunction,
        Self::TargetTriple,
        Self::NativeOutputKind,
        Self::PrepareJit,
    ];

    fn flag(self) -> &'static str {
        match self {
            Self::Features => "--features",
            Self::CaptureOrigin => "--capture-origin",
            Self::EmissionScope => "--emission-scope",
            Self::Daemon => "--daemon",
            Self::Socket => "--socket",
            Self::Stdio => "--stdio",
            Self::Corpus => "--corpus",
            Self::Build => "--build",
            Self::Library => "--library",
            Self::Image => "--image",
            Self::NativeBatchJobFile => "--native-batch-job-file",
            Self::ExpectedWorkerImage => "--expected-worker-image",
            Self::Target => "--target",
            Self::Output => "--output",
            Self::IrFile => "--ir-file",
            Self::FactGraphOutput => "--fact-graph-output",
            Self::FactGraphFunction => "--fact-graph-function",
            Self::TargetTriple => "--target-triple",
            Self::NativeOutputKind => "--native-output-kind",
            Self::PrepareJit => "--prepare-jit-application",
        }
    }

    fn takes_value(self) -> bool {
        !matches!(
            self,
            Self::Features
                | Self::Daemon
                | Self::Stdio
                | Self::Corpus
                | Self::Build
                | Self::Library
                | Self::Image
        )
    }

    /// The `--target` whose backend reads this option, if only one does.
    fn owning_target(self) -> Option<&'static str> {
        match self {
            Self::TargetTriple | Self::NativeOutputKind | Self::PrepareJit => Some("native"),
            _ => None,
        }
    }

    fn from_flag(flag: &str) -> Option<Self> {
        Self::OPTIONS
            .iter()
            .copied()
            .find(|option| option.flag() == flag)
    }
}

/// The options one command line supplied; a flag without a value records "".
struct SuppliedOptions<'a> {
    values: [Option<&'a str>; BackendOption::OPTIONS.len()],
}

impl<'a> SuppliedOptions<'a> {
    fn parse(args: &'a [String]) -> io::Result<Self> {
        let mut supplied = Self {
            values: [None; BackendOption::OPTIONS.len()],
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let option = BackendOption::from_flag(arg)
                .ok_or_else(|| invalid(format!("unknown molt-backend argument {arg:?}")))?;
            let value = if option.takes_value() {
                args.next()
                    .ok_or_else(|| invalid(format!("{} requires a value", option.flag())))?
                    .as_str()
            } else {
                ""
            };
            let slot = &mut supplied.values[option as usize];
            if slot.is_some() {
                return Err(invalid(format!("{} may appear only once", option.flag())));
            }
            *slot = Some(value);
        }
        Ok(supplied)
    }

    fn get(&self, option: BackendOption) -> Option<&'a str> {
        self.values[option as usize]
    }

    fn has(&self, option: BackendOption) -> bool {
        self.get(option).is_some()
    }

    /// Refuse every supplied option outside `allowed`; `command` names the
    /// option that selected the command.
    fn only(&self, command: BackendOption, allowed: &[BackendOption]) -> io::Result<()> {
        match BackendOption::OPTIONS
            .iter()
            .copied()
            .find(|option| self.has(*option) && *option != command && !allowed.contains(option))
        {
            Some(extra) => Err(invalid(format!(
                "{} cannot be combined with {}",
                command.flag(),
                extra.flag()
            ))),
            None => Ok(()),
        }
    }
}

impl<'a> BackendCommand<'a> {
    /// Parse the arguments after the program name.
    pub(crate) fn parse(args: &'a [String]) -> io::Result<Self> {
        let supplied = SuppliedOptions::parse(args)?;
        if supplied.has(BackendOption::Features) {
            supplied.only(BackendOption::Features, &[])?;
            return Ok(Self::Features);
        }
        if supplied.has(BackendOption::Build) {
            supplied.only(BackendOption::Build, &[])?;
            return Ok(Self::Build);
        }
        if supplied.has(BackendOption::Library) {
            supplied.only(BackendOption::Library, &[])?;
            return Ok(Self::Library);
        }
        if supplied.has(BackendOption::Image) {
            supplied.only(BackendOption::Image, &[BackendOption::Stdio])?;
            return Ok(Self::Image(if supplied.has(BackendOption::Stdio) {
                ImageInput::Stdio
            } else {
                ImageInput::Once
            }));
        }
        if supplied.has(BackendOption::Corpus) {
            supplied.only(BackendOption::Corpus, &[])?;
            return Ok(Self::Corpus);
        }
        if supplied.has(BackendOption::Stdio) {
            supplied.only(BackendOption::Stdio, &[])?;
            return Ok(Self::Stdio);
        }
        if supplied.has(BackendOption::Daemon) {
            supplied.only(
                BackendOption::Daemon,
                &[BackendOption::Socket, BackendOption::EmissionScope],
            )?;
            return daemon_command(&supplied);
        }
        if let Some(job_file) = supplied.get(BackendOption::NativeBatchJobFile) {
            supplied.only(
                BackendOption::NativeBatchJobFile,
                &[
                    BackendOption::Output,
                    BackendOption::EmissionScope,
                    BackendOption::ExpectedWorkerImage,
                ],
            )?;
            return native_batch_command(
                job_file,
                supplied.get(BackendOption::Output),
                supplied.get(BackendOption::EmissionScope),
                supplied.get(BackendOption::ExpectedWorkerImage),
            );
        }
        if supplied.has(BackendOption::ExpectedWorkerImage) {
            return Err(invalid(
                "--expected-worker-image requires --native-batch-job-file",
            ));
        }
        if supplied.has(BackendOption::Socket) {
            return Err(invalid("--socket requires --daemon"));
        }
        compile_args(&supplied).map(Self::Compile)
    }
}

#[cfg(molt_backend_daemon)]
fn daemon_command<'a>(supplied: &SuppliedOptions<'a>) -> io::Result<BackendCommand<'a>> {
    let socket_path = supplied
        .get(BackendOption::Socket)
        .ok_or_else(|| invalid("--daemon requires --socket"))?;
    Ok(BackendCommand::Daemon {
        socket_path,
        emission_scope: supplied.get(BackendOption::EmissionScope),
    })
}

#[cfg(not(molt_backend_daemon))]
fn daemon_command<'a>(_: &SuppliedOptions<'a>) -> io::Result<BackendCommand<'a>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "--daemon needs a Unix host and a molt-backend built with native-backend",
    ))
}

#[cfg(feature = "native-backend")]
fn native_batch_command<'a>(
    job_file: &'a str,
    output_path: Option<&'a str>,
    emission_scope: Option<&'a str>,
    expected_image: Option<&'a str>,
) -> io::Result<BackendCommand<'a>> {
    Ok(BackendCommand::NativeBatchJob {
        job_file,
        expected_image,
        emission_scope,
        output_path: output_path
            .ok_or_else(|| invalid("--native-batch-job-file requires --output"))?,
    })
}

#[cfg(not(feature = "native-backend"))]
fn native_batch_command<'a>(
    _: &'a str,
    _: Option<&'a str>,
    _: Option<&'a str>,
    _: Option<&'a str>,
) -> io::Result<BackendCommand<'a>> {
    Err(missing_backend("native-backend"))
}

fn compile_args<'a>(supplied: &SuppliedOptions<'a>) -> io::Result<BackendCompileArgs<'a>> {
    let target_name = supplied.get(BackendOption::Target).unwrap_or("native");
    if let Some((option, owner)) = BackendOption::OPTIONS.iter().copied().find_map(|option| {
        option
            .owning_target()
            .filter(|owner| supplied.has(option) && *owner != target_name)
            .map(|owner| (option, owner))
    }) {
        return Err(invalid(format!(
            "{} requires --target {owner}",
            option.flag()
        )));
    }
    let fact_graph = match (
        supplied.get(BackendOption::FactGraphOutput),
        supplied.get(BackendOption::FactGraphFunction),
    ) {
        (Some(output_path), Some(function_name)) => Some(FactGraphCliRequest {
            output_path,
            function_name,
        }),
        (None, None) => None,
        _ => {
            return Err(invalid(
                "--fact-graph-output and --fact-graph-function must be supplied together",
            ));
        }
    };
    let target = match target_name {
        "native" => native_target(supplied)?,
        other => {
            // A wasm32 program compiles as a native job for its target triple.
            return Err(invalid(format!(
                "unknown --target {other:?}; expected native (a wasm32 program \
                 compiles as a native job with --target-triple)"
            )));
        }
    };
    let capture_origin = supplied.get(BackendOption::CaptureOrigin);
    let emission_scope = supplied.get(BackendOption::EmissionScope);
    if emission_scope.is_some() && capture_origin.is_none() {
        return Err(invalid(
            "--emission-scope requires --capture-origin for one-shot compilation",
        ));
    }
    if capture_origin.is_some() && (fact_graph.is_some() || target_name != "native") {
        return Err(invalid(
            "origin capture requires a native compilation without fact-graph emission",
        ));
    }
    let prepare_jit = supplied.get(BackendOption::PrepareJit);
    if prepare_jit.is_some()
        && (capture_origin.is_some()
            || fact_graph.is_some()
            || !supplied.has(BackendOption::Output))
    {
        return Err(invalid(
            "--prepare-jit-application requires --output without origin or fact-graph emission",
        ));
    }
    Ok(BackendCompileArgs {
        prepare_jit,
        capture_origin,
        emission_scope,
        target,
        output_path: supplied.get(BackendOption::Output),
        ir_file_path: supplied.get(BackendOption::IrFile),
        fact_graph,
    })
}

#[cfg(feature = "native-backend")]
fn native_target(supplied: &SuppliedOptions<'_>) -> io::Result<BackendTarget> {
    let output_kind = supplied
        .get(BackendOption::NativeOutputKind)
        .map(crate::backend_process::NativeArtifactKind::parse)
        .transpose()
        .map_err(invalid)?
        .unwrap_or_default();
    Ok(BackendTarget::Native(NativeTargetOptions {
        target_triple: supplied.get(BackendOption::TargetTriple).map(str::to_owned),
        output_kind,
    }))
}

#[cfg(not(feature = "native-backend"))]
fn native_target(_: &SuppliedOptions<'_>) -> io::Result<BackendTarget> {
    Err(missing_backend("native-backend"))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(not(feature = "native-backend"))]
fn missing_backend(feature: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "molt-backend was built without {feature}; rebuild with: cargo build -p molt-backend --features {feature}"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_parsed<R>(args: &[&str], check: impl FnOnce(io::Result<BackendCommand<'_>>) -> R) -> R {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        check(BackendCommand::parse(&args))
    }

    fn rejection(args: &[&str]) -> (io::ErrorKind, String) {
        with_parsed(args, |parsed| {
            let error = parsed.expect_err("the backend must refuse this command line");
            (error.kind(), error.to_string())
        })
    }

    #[test]
    fn option_table_indexes_each_option_once() {
        for (index, option) in BackendOption::OPTIONS.iter().copied().enumerate() {
            assert_eq!(option as usize, index, "{option:?}");
            assert_eq!(BackendOption::from_flag(option.flag()), Some(option));
        }
    }

    #[test]
    fn malformed_command_lines_fail_instead_of_being_ignored() {
        for (args, expected) in [
            (
                &["--image", "--corpus"][..],
                "--image cannot be combined with --corpus",
            ),
            (&["--frobnicate"][..], "unknown molt-backend argument"),
            (&["wasm"][..], "unknown molt-backend argument"),
            (
                &["--output", "a", "--output", "b"][..],
                "may appear only once",
            ),
            (&["--output"][..], "--output requires a value"),
            (&["--target", "jvm"][..], "unknown --target \"jvm\""),
            (&["--wasm-link"][..], "unknown molt-backend argument"),
            (&["--target", "wasm"][..], "unknown --target \"wasm\""),
            (
                &["--fact-graph-output", "graph.json"][..],
                "must be supplied together",
            ),
            (
                &["--features", "--output", "out"][..],
                "--features cannot be combined with --output",
            ),
            (
                &["--socket", "backend.sock"][..],
                "--socket requires --daemon",
            ),
            (
                &["--daemon", "--socket", "backend.sock", "--target", "native"][..],
                "--daemon cannot be combined with --target",
            ),
        ] {
            let (kind, message) = rejection(args);
            assert_eq!(kind, io::ErrorKind::InvalidInput, "{args:?}: {message}");
            assert!(message.contains(expected), "{args:?}: {message}");
        }
    }

    #[test]
    fn features_is_a_command_of_its_own() {
        with_parsed(&["--features"], |parsed| {
            assert_eq!(parsed.expect("features"), BackendCommand::Features);
        });
    }

    #[cfg(feature = "native-backend")]
    #[test]
    fn native_artifact_kind_is_explicit_and_fail_closed() {
        use crate::backend_process::NativeArtifactKind;
        for (args, expected) in [
            (&[][..], Some(NativeArtifactKind::Object)),
            (
                &["--native-output-kind", "object"][..],
                Some(NativeArtifactKind::Object),
            ),
            (
                &["--native-output-kind", "archive"][..],
                Some(NativeArtifactKind::Archive),
            ),
            (&["--native-output-kind"][..], None),
            (&["--native-output-kind", "static-library"][..], None),
            (
                &[
                    "--native-output-kind",
                    "object",
                    "--native-output-kind",
                    "archive",
                ][..],
                None,
            ),
        ] {
            let kind = with_parsed(args, |parsed| match parsed {
                Ok(BackendCommand::Compile(BackendCompileArgs {
                    target: BackendTarget::Native(options),
                    ..
                })) => Some(options.output_kind),
                Ok(other) => panic!("{args:?} parsed as {other:?}"),
                Err(_) => None,
            });
            assert_eq!(kind, expected, "{args:?}");
        }
    }

    #[cfg(feature = "native-backend")]
    #[test]
    fn python_native_compile_argv_parses_exactly() {
        // src/molt/cli/factgraph.py::backend_command_prefix plus backend_compile.py.
        let args = [
            "--target-triple",
            "aarch64-apple-darwin",
            "--native-output-kind",
            "archive",
            "--output",
            "build/app.a",
            "--ir-file",
            "build/app.ir.msgpack",
        ];
        with_parsed(&args, |parsed| {
            assert_eq!(
                parsed.expect("native compile"),
                BackendCommand::Compile(BackendCompileArgs {
                    target: BackendTarget::Native(NativeTargetOptions {
                        target_triple: Some("aarch64-apple-darwin".to_string()),
                        output_kind: crate::backend_process::NativeArtifactKind::Archive,
                    }),
                    output_path: Some("build/app.a"),
                    ir_file_path: Some("build/app.ir.msgpack"),
                    prepare_jit: None,
                    fact_graph: None,
                    capture_origin: None,
                    emission_scope: None,
                })
            );
        });
    }

    #[cfg(feature = "native-backend")]
    #[test]
    fn native_batch_worker_argv_parses_and_requires_its_output() {
        // native_batch/worker/spawn.rs spawns exactly this shape.
        with_parsed(
            &[
                "--native-batch-job-file",
                "job.msgpack",
                "--output",
                "job.o",
            ],
            |parsed| {
                assert_eq!(
                    parsed.expect("batch job"),
                    BackendCommand::NativeBatchJob {
                        expected_image: None,
                        job_file: "job.msgpack",
                        emission_scope: None,
                        output_path: "job.o",
                    }
                );
            },
        );
        let (_, message) = rejection(&["--native-batch-job-file", "job.msgpack"]);
        assert!(message.contains("requires --output"), "{message}");
        let (_, message) = rejection(&[
            "--native-batch-job-file",
            "job.msgpack",
            "--output",
            "o",
            "--ir-file",
            "i",
        ]);
        assert!(
            message.contains("cannot be combined with --ir-file"),
            "{message}"
        );
    }

    #[cfg(molt_backend_daemon)]
    #[test]
    fn daemon_command_requires_its_socket() {
        with_parsed(&["--daemon", "--socket", "backend.sock"], |parsed| {
            assert_eq!(
                parsed.expect("daemon"),
                BackendCommand::Daemon {
                    socket_path: "backend.sock",
                    emission_scope: None
                }
            );
        });
        let (_, message) = rejection(&["--daemon"]);
        assert!(message.contains("--daemon requires --socket"), "{message}");
    }
}
