// Command and argument helpers for tests that run tools in Cargo artifact directories.
include!("cargo_test_artifact_directory.rs");

use std::ffi::{OsStr, OsString};
use std::path::Component;
use std::process::Command;

impl CargoTestArtifacts {
    /// Preserve canonical filesystem custody, but do not transport Windows
    /// device paths through compiler/linker argument parsers. Child tools work
    /// in the owned directory and receive lossless, explicitly relative paths.
    /// Resolve an explicitly relative tool before changing its working directory;
    /// a bare executable name retains the ordinary PATH lookup contract.
    pub fn command(&self, program: impl AsRef<OsStr>) -> io::Result<Command> {
        let program = Path::new(program.as_ref());
        let mut parts = program.components();
        let bare_name =
            matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
        let program = if !program.is_absolute() && !bare_name {
            std::path::absolute(program)?
        } else {
            program.to_path_buf()
        };
        let mut command = Command::new(program);
        command.current_dir(&self.path);
        Ok(command)
    }

    /// Prefix an artifact path without formatting through UTF-8 or inserting
    /// shell quotes. Only descendants of this exact owner can be transported;
    /// `./` also keeps a filename beginning with `-` or `@` out of option and
    /// response-file syntax. The file may be an output that does not exist yet.
    pub fn argument(&self, prefix: &str, path: &Path) -> io::Result<OsString> {
        let relative = path.strip_prefix(&self.path).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact argument is outside its owner",
            )
        })?;
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact argument must be a descendant without traversal",
            ));
        }
        let mut argument = OsString::from(prefix);
        argument.push(Path::new(".").join(relative));
        Ok(argument)
    }
}
