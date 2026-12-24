//! The `build` command line as the request key reads it.
//!
//! The key holds what selects the output. An option that changes nothing but
//! printed text (`BuildOptionRole::Presents`, and `Quiet`, which the launcher
//! reads itself) is left out, so the same build with and without it has one
//! key and one record. Every other option is keyed in one spelling:
//! `--name` then its value, whichever way the command line wrote it.
//!
//! The reader is strict. It reads exact option spellings only. A form it
//! does not read (an abbreviated option, clustered short options, a value
//! that starts with `-`) gets no record: Python parses and builds it. The
//! value of an option the key leaves out must be one of the parser's
//! choices, so a request the parser refuses never hits a record.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use crate::selection_generated::{BUILD_OPTIONS, BuildOption, BuildOptionRole};

/// What the launcher read from one `build` command line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuildArguments {
    /// The arguments the request key covers.
    pub keyed: Vec<OsString>,
    /// The request hides its success line.
    pub quiet: bool,
}

fn option(spelling: &[u8]) -> Option<&'static BuildOption> {
    BUILD_OPTIONS
        .binary_search_by(|row| row.spelling.as_bytes().cmp(spelling))
        .ok()
        .map(|index| &BUILD_OPTIONS[index])
}

/// Read `args`, whose first member is `build`. `None`: a form this reader
/// does not cover.
pub(crate) fn read(args: &[OsString]) -> Option<BuildArguments> {
    let (verb, rest) = args.split_first()?;
    let mut read = BuildArguments {
        keyed: vec![verb.clone()],
        quiet: false,
    };
    let mut rest = rest.iter();
    while let Some(argument) = rest.next() {
        let bytes = argument.as_bytes();
        if bytes == b"--" {
            // Everything after it is positional.
            read.keyed.push(argument.clone());
            read.keyed.extend(rest.cloned());
            break;
        }
        if bytes.first() != Some(&b'-') || bytes == b"-" {
            read.keyed.push(argument.clone());
            continue;
        }
        // `--name=value`: the value is any bytes after the first `=`.
        let (name, inline) = match bytes.iter().position(|byte| *byte == b'=') {
            Some(at) if bytes.starts_with(b"--") => (&bytes[..at], Some(&bytes[at + 1..])),
            _ => (bytes, None),
        };
        let row = option(name)?;
        let value = match (row.value, inline) {
            (true, Some(value)) => Some(OsStr::from_bytes(value).to_owned()),
            (true, None) => {
                let value = rest.next()?;
                let bytes = value.as_bytes();
                if bytes.first() == Some(&b'-') && bytes != b"-" {
                    return None;
                }
                Some(value.clone())
            }
            (false, None) => None,
            (false, Some(_)) => return None,
        };
        match row.role {
            BuildOptionRole::Selects => {
                read.keyed.push(OsString::from(row.canonical));
                read.keyed.extend(value);
            }
            BuildOptionRole::Presents | BuildOptionRole::Quiet => {
                if value.is_some_and(|value| {
                    !row.choices
                        .iter()
                        .any(|choice| choice.as_bytes() == value.as_bytes())
                }) {
                    return None;
                }
                read.quiet |= row.role == BuildOptionRole::Quiet;
            }
        }
    }
    Some(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<OsString> {
        text.iter().map(OsString::from).collect()
    }

    #[test]
    fn what_changes_only_printed_text_is_not_in_the_key() {
        let keyed = arguments(&["build", "app.py", "--out-dir", "out"]);
        let plain = read(&keyed).expect("plain");
        assert_eq!((plain.keyed, plain.quiet), (keyed.clone(), false));
        // Each presentation option leaves the key as it was, and one spelling
        // of an option keys as the other.
        for (shown, quiet) in [
            (&["build", "app.py", "--out-dir=out"][..], false),
            (&["build", "app.py", "-q", "--out-dir", "out"][..], true),
            (
                &["build", "app.py", "--out-dir", "out", "--quiet"][..],
                true,
            ),
            (
                &["build", "app.py", "--progress", "off", "--out-dir=out"][..],
                false,
            ),
            (
                &[
                    "build",
                    "--progress=plain",
                    "--headless",
                    "app.py",
                    "--out-dir",
                    "out",
                ][..],
                false,
            ),
        ] {
            let read = read(&arguments(shown)).expect("read");
            assert_eq!(
                (read.keyed, read.quiet),
                (keyed.clone(), quiet),
                "{shown:?}"
            );
        }
        // An option that selects the output stays, with its value. `--verbose`
        // is one: it selects the link policy.
        let selecting = read(&arguments(&[
            "build",
            "app.py",
            "-P",
            "--target=wasm",
            "--verbose",
        ]));
        assert_eq!(
            selecting.expect("selecting").keyed,
            arguments(&[
                "build",
                "app.py",
                "--safe-path",
                "--target",
                "wasm",
                "--verbose"
            ])
        );
        // After `--` nothing is an option.
        let positional = read(&arguments(&["build", "--", "--quiet"])).expect("positional");
        assert_eq!(
            (positional.keyed, positional.quiet),
            (arguments(&["build", "--", "--quiet"]), false)
        );
        // Forms this reader does not cover, and requests the parser refuses,
        // get no key.
        for unread in [
            &["build", "app.py", "--verb"][..],
            &["build", "app.py", "-qP"][..],
            &["build", "app.py", "--out-dir"][..],
            &["build", "app.py", "--out-dir", "--verbose"][..],
            &["build", "app.py", "--quiet=1"][..],
            &["build", "app.py", "--no-such-option"][..],
            &["build", "app.py", "--progress=bogus"][..],
            &["build", "--module", "pkg", "--progress", "app.py"][..],
            &["build", "app.py", "--progress"][..],
        ] {
            assert_eq!(read(&arguments(unread)), None, "{unread:?}");
        }
    }
}
