//! What a user reads for each cause that stops a build before its image.

use std::fmt::{Display, Formatter, Result};

use super::{BuildFault, BuildRefusal, CapabilityRefusal, Source};
use crate::backend_process::cause_text::word;

impl Display for BuildRefusal {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Unwired(source) => write!(f, "the compiler does not read {source} yet"),
            Self::PathEntry(path) => write!(
                f,
                "a file of the environment is not UTF-8, or a .pth file names an archive: {}",
                path.display()
            ),
            Self::Capabilities(CapabilityRefusal { file, cause }) => write!(
                f,
                "{}: the runtime does not take these capabilities: {cause}",
                file.display()
            ),
            Self::Config(refusal) => refusal.fmt(f),
            Self::Image => {
                f.write_str("the program has no image, for the causes of its own report")
            }
        }
    }
}

impl Display for BuildFault {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Host(fault) => write!(f, "the host does not let the build read {fault}"),
            Self::Output(fault) => write!(f, "no output can be made at {fault}"),
            Self::MissingRoot(path) => write!(f, "{} is not there", path.display()),
            Self::RelativePath(path) => {
                write!(
                    f,
                    "the build request has a relative path: {}",
                    path.display()
                )
            }
            Self::NotText(path) => write!(f, "a path is not UTF-8: {}", path.display()),
            Self::NoOutput => f.write_str("the build request names no output"),
            Self::FinalRowsAlone => {
                f.write_str("the build request asks for the final rows of no program")
            }
            Self::SameOutput(path) => {
                write!(f, "two outputs have one place: {}", path.display())
            }
            Self::Profile { requested, receipt } => write!(
                f,
                "the build asks for the stdlib profile {}, and the toolchain receipt has {}",
                word(requested),
                word(receipt)
            ),
            Self::BuildProfile { requested, receipt } => write!(
                f,
                "the build asks for the build profile {}, and the toolchain receipt has {}",
                word(requested),
                word(receipt)
            ),
            Self::FixedCapabilities => {
                f.write_str("the toolchain receipt has the capabilities of its own step")
            }
            Self::NoEntry => {
                f.write_str("neither the command nor the project's config names an entry")
            }
            Self::EntryDirectory(path) => {
                write!(f, "the script is a directory: {}", path.display())
            }
            Self::Python { asked, have } => write!(
                f,
                "the toolchain has no Python {asked}: it has {}",
                have.join(", ")
            ),
            Self::Capabilities(cause) => {
                write!(f, "the runtime does not take these capabilities: {cause}")
            }
            Self::PythonSources(release) => write!(
                f,
                "the library of Python {release} is not installed: \
                 run `molt setup --install-stdlib-sources {release}`"
            ),
        }
    }
}

impl Display for Source {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            Self::SystemSitePackages => {
                "an environment that also sees the packages of its base interpreter"
            }
            Self::EntryDirectory => "a directory as the entry",
        })
    }
}
