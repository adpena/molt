//! Admitted Python target identity, shared by bootstrap, C views and runtime.

pub use crate::python_version_generated::{
    PythonReleaseLevel, PythonVersionInfo, TargetPythonFeature, target_has,
};

impl PythonVersionInfo {
    pub const fn major_minor(self) -> (i64, i64) {
        (self.major, self.minor)
    }

    pub const fn at_least(self, major: i64, minor: i64) -> bool {
        self.major > major || (self.major == major && self.minor >= minor)
    }

    pub const fn hex(self) -> u32 {
        let major = (self.major as u32 & 0xff) << 24;
        let minor = (self.minor as u32 & 0xff) << 16;
        let micro = (self.micro as u32 & 0xff) << 8;
        let level = (self.releaselevel as u32) << 4;
        let serial = self.serial as u32 & 0xf;
        major | minor | micro | level | serial
    }

    /// The version whose `hex` is `hex`. None when no release level has its code.
    pub const fn from_hex(hex: u32) -> Option<Self> {
        let releaselevel = match hex >> 4 & 0xf {
            0xa => PythonReleaseLevel::Alpha,
            0xb => PythonReleaseLevel::Beta,
            0xc => PythonReleaseLevel::Candidate,
            0xf => PythonReleaseLevel::Final,
            _ => return None,
        };
        Some(Self {
            major: (hex >> 24) as i64,
            minor: (hex >> 16 & 0xff) as i64,
            micro: (hex >> 8 & 0xff) as i64,
            releaselevel,
            serial: (hex & 0xf) as i64,
        })
    }
}
