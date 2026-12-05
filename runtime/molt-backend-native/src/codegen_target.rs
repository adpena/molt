//! The machine one compilation generates code for, from its target triple.

use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;

/// A native triple other than the compiler's own machine, from the closed set
/// the pinned LLVM SDK builds (config/llvm_toolchain_arches.toml
/// `required_targets`: AArch64 and X86) on the operating systems Molt links.
/// The perf signal cross-builds `x86_64-apple-darwin` on an arm64 Mac for the
/// Intel Mac mini (tools/perf_instructions.py, remote placement).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTriple {
    Aarch64AppleDarwin,
    X86_64AppleDarwin,
    Aarch64UnknownLinuxGnu,
    X86_64UnknownLinuxGnu,
    Aarch64PcWindowsMsvc,
    X86_64PcWindowsMsvc,
}

/// The LLVM backend family a native triple needs initialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeArch {
    Aarch64,
    X86_64,
}

impl NativeTriple {
    const ALL: [Self; 6] = [
        Self::Aarch64AppleDarwin,
        Self::X86_64AppleDarwin,
        Self::Aarch64UnknownLinuxGnu,
        Self::X86_64UnknownLinuxGnu,
        Self::Aarch64PcWindowsMsvc,
        Self::X86_64PcWindowsMsvc,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aarch64AppleDarwin => "aarch64-apple-darwin",
            Self::X86_64AppleDarwin => "x86_64-apple-darwin",
            Self::Aarch64UnknownLinuxGnu => "aarch64-unknown-linux-gnu",
            Self::X86_64UnknownLinuxGnu => "x86_64-unknown-linux-gnu",
            Self::Aarch64PcWindowsMsvc => "aarch64-pc-windows-msvc",
            Self::X86_64PcWindowsMsvc => "x86_64-pc-windows-msvc",
        }
    }

    pub const fn arch(self) -> NativeArch {
        match self {
            Self::Aarch64AppleDarwin
            | Self::Aarch64UnknownLinuxGnu
            | Self::Aarch64PcWindowsMsvc => NativeArch::Aarch64,
            Self::X86_64AppleDarwin | Self::X86_64UnknownLinuxGnu | Self::X86_64PcWindowsMsvc => {
                NativeArch::X86_64
            }
        }
    }

    pub fn parse(triple: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == triple)
    }
}

/// Whether `triple` names the compiler's own machine: its architecture and
/// operating system components, never a substring, equal the host's. Any host
/// architecture qualifies, admitted cross triple or not.
fn names_host(triple: &str) -> bool {
    let parts: Vec<&str> = triple.split('-').collect();
    let arch = match parts.first().copied() {
        Some("arm64") => "aarch64",
        Some(arch) => arch,
        None => return false,
    };
    // LLVM's own default triple versions the OS (`arm64-apple-darwin25.4.0`).
    let os = parts.iter().skip(1).find_map(|part| {
        if part.starts_with("darwin") || part.starts_with("macos") {
            Some("macos")
        } else if *part == "linux" {
            Some("linux")
        } else if *part == "windows" {
            Some("windows")
        } else {
            None
        }
    });
    arch == std::env::consts::ARCH && os == Some(std::env::consts::OS)
}

/// `Host` emits a native object for the compiler's own machine, with its CPU.
/// `Native` emits one for another admitted native triple, with that
/// architecture's baseline CPU. The wasm32 targets emit a relocatable
/// WebAssembly object for wasm-ld, linked against the runtime's relocatable
/// module of the same triple: 32-bit pointers inside the same 64-bit
/// NaN-boxed words. Only LLVM generates WebAssembly. `Wasm32Wasip1` is the
/// WASI cell and `Wasm32Unknown` the freestanding one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodegenTarget {
    Host,
    Native(NativeTriple),
    Wasm32Wasip1,
    Wasm32Unknown,
}

impl CodegenTarget {
    /// The target a backend target triple selects. No triple, or the
    /// compiler's own, is the host. Another admitted native triple is a cross
    /// target; any other triple is refused, never silently the host.
    pub fn from_target_triple(triple: Option<&str>) -> Self {
        // An empty triple is an LLVM module that set none: the host.
        match triple.map(str::trim).filter(|triple| !triple.is_empty()) {
            None => Self::Host,
            Some("wasm32-wasip1") => Self::Wasm32Wasip1,
            Some("wasm32-unknown-unknown") => Self::Wasm32Unknown,
            Some(other) if other.starts_with("wasm") => {
                panic!("no code generator targets WebAssembly triple {other:?}")
            }
            Some(other) if names_host(other) => Self::Host,
            Some(other) => match NativeTriple::parse(other) {
                Some(native) => Self::Native(native),
                None => panic!("no code generator targets native triple {other:?}"),
            },
        }
    }

    /// Entries wrapped by the WebAssembly application metadata owner. The main
    /// entry is required; host initialization is wrapped whenever it is defined.
    pub const fn wrapped_application_entries(self) -> &'static [(CompiledExecutionEntry, bool)] {
        if self.is_wasm() {
            &[
                (CompiledExecutionEntry::MoltMain, true),
                (CompiledExecutionEntry::MoltHostInit, false),
            ]
        } else {
            &[]
        }
    }

    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm32Wasip1 | Self::Wasm32Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::{CodegenTarget, NativeArch, NativeTriple};

    #[test]
    fn the_target_triple_selects_the_code_generator_target() {
        assert_eq!(CodegenTarget::from_target_triple(None), CodegenTarget::Host);
        let host = format!(
            "{}-{}",
            std::env::consts::ARCH,
            match std::env::consts::OS {
                "macos" => "apple-darwin",
                "linux" => "unknown-linux-gnu",
                _ => "pc-windows-msvc",
            }
        );
        assert_eq!(
            CodegenTarget::from_target_triple(Some(&host)),
            CodegenTarget::Host
        );
        if std::env::consts::OS == "macos" && std::env::consts::ARCH == "aarch64" {
            // LLVM's default host triple spells the arch and versions the OS.
            assert_eq!(
                CodegenTarget::from_target_triple(Some("arm64-apple-darwin25.4.0")),
                CodegenTarget::Host
            );
        }
        assert_eq!(
            CodegenTarget::from_target_triple(Some("wasm32-wasip1")),
            CodegenTarget::Wasm32Wasip1
        );
        assert_eq!(
            CodegenTarget::from_target_triple(Some("wasm32-unknown-unknown")),
            CodegenTarget::Wasm32Unknown
        );
        assert!(CodegenTarget::Wasm32Wasip1.is_wasm());
        assert!(!CodegenTarget::Host.is_wasm());
    }

    #[test]
    fn another_native_triple_is_a_cross_target_never_the_host() {
        let cross = if std::env::consts::ARCH == "aarch64" {
            NativeTriple::X86_64AppleDarwin
        } else {
            NativeTriple::Aarch64AppleDarwin
        };
        let host_is_macos = std::env::consts::OS == "macos";
        let selected = CodegenTarget::from_target_triple(Some(cross.as_str()));
        if host_is_macos {
            assert_eq!(selected, CodegenTarget::Native(cross));
        }
        assert_eq!(
            NativeTriple::parse("x86_64-apple-darwin").map(NativeTriple::arch),
            Some(NativeArch::X86_64)
        );
        assert_eq!(NativeTriple::parse("riscv64gc-unknown-linux-gnu"), None);
    }

    #[test]
    #[should_panic(expected = "no code generator targets native triple")]
    fn an_unadmitted_cross_triple_is_refused() {
        CodegenTarget::from_target_triple(Some("riscv64gc-unknown-none-elf"));
    }

    #[test]
    #[should_panic(expected = "no code generator targets WebAssembly triple")]
    fn an_unknown_webassembly_triple_is_refused() {
        CodegenTarget::from_target_triple(Some("wasm64-unknown-unknown"));
    }
}
