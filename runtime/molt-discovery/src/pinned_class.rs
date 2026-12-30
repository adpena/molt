//! Class statements in pinned stdlib modules that bind a runtime-owned class
//! (`docs/design/foundation/import_native_class_binding.md`).
//!
//! The receipts come from `tools/gen_intrinsics.py`. This module recomputes
//! every digest from the source that the compiler has, so a wrong or old
//! receipt refuses the program. It never trusts the generator.

use std::fmt;

use molt_codegen_abi::RuntimeCallable;
use sha2::{Digest, Sha256};

use crate::pinned_classes_generated::PINNED_CLASSES;
use crate::{Node, NodeId, TargetMinor, Tree};

/// Who supplies a member of a pinned class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberSource {
    /// The runtime class has it. The compiler drops the Python statement.
    Native,
    /// The class statement stores it on the runtime class.
    Pinned,
}

/// One statement of the class body, in source order. A property getter and
/// its setter are two members with one name. The name serves messages only.
pub(crate) struct PinnedMember {
    pub name: &'static str,
    pub source: MemberSource,
    pub digest: [u8; 32],
}

pub(crate) struct PinnedClassReceipt {
    pub class: RuntimeCallable,
    pub module: &'static str,
    pub qualname: &'static str,
    pub release: &'static str,
    pub minor: u8,
    pub header: [u8; 32],
    pub members: &'static [PinnedMember],
}

/// The admitted binding: the runtime class and who supplies each statement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedClass {
    /// Returns the runtime-owned class.
    pub class: RuntimeCallable,
    pub members: Vec<(NodeId, MemberSource)>,
}

/// The pinned source and the receipt differ.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedClassRefusal {
    class: String,
    member: Option<String>,
    release: &'static str,
}

impl fmt::Display for PinnedClassRefusal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: ", self.class)?;
        match &self.member {
            Some(member) => write!(out, "member '{member}'")?,
            None => write!(out, "the class header")?,
        }
        write!(
            out,
            " is not in the native class receipt for CPython {}",
            self.release
        )
    }
}

/// Resolve each runtime-owned class statement of one stdlib module, once, at
/// admission. Later stages carry the typed class and compare no name.
pub fn pinned_classes(
    tree: &Tree,
    source: &str,
    module: &str,
    target: TargetMinor,
) -> Result<Vec<(NodeId, PinnedClass)>, PinnedClassRefusal> {
    admit(PINNED_CLASSES, tree, source, module, target)
}

fn admit(
    receipts: &[PinnedClassReceipt],
    tree: &Tree,
    source: &str,
    module: &str,
    target: TargetMinor,
) -> Result<Vec<(NodeId, PinnedClass)>, PinnedClassRefusal> {
    let mut admitted = Vec::new();
    let mut lines = None;
    for receipt in receipts
        .iter()
        .filter(|receipt| receipt.module == module && receipt.minor == target.minor())
    {
        let lines = lines.get_or_insert_with(|| source.split('\n').collect::<Vec<_>>());
        let refusal = |member: Option<&str>| PinnedClassRefusal {
            class: format!("{module}.{}", receipt.qualname),
            member: member.map(str::to_owned),
            release: receipt.release,
        };
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            return Err(refusal(None));
        };
        let mut found = body.iter().copied().filter(|&id| {
            matches!(tree.node(id), Node::ClassDef { .. })
                && tree.definition_name(id) == Some(receipt.qualname)
        });
        let (Some(id), None) = (found.next(), found.next()) else {
            return Err(refusal(None));
        };
        let Node::ClassDef { body, .. } = tree.node(id) else {
            return Err(refusal(None));
        };
        let first = body.first().map_or(0, |&member| first_line(tree, member));
        if digest(lines, first_line(tree, id), first.saturating_sub(1)) != Some(receipt.header) {
            return Err(refusal(None));
        }
        let mut members = Vec::with_capacity(body.len());
        for (index, &member) in body.iter().enumerate() {
            let last = tree.position(member).map_or(0, |at| at.end_line);
            let expected = receipt.members.get(index);
            match expected {
                Some(row) if digest(lines, first_line(tree, member), last) == Some(row.digest) => {
                    members.push((member, row.source));
                }
                _ => {
                    let name = tree
                        .definition_name(member)
                        .or(expected.map(|row| row.name))
                        .unwrap_or("?");
                    return Err(refusal(Some(name)));
                }
            }
        }
        if let Some(missing) = receipt.members.get(body.len()) {
            return Err(refusal(Some(missing.name)));
        }
        admitted.push((
            id,
            PinnedClass {
                class: receipt.class,
                members,
            },
        ));
    }
    Ok(admitted)
}

/// The first decorator's line, or the statement's own line.
fn first_line(tree: &Tree, id: NodeId) -> u32 {
    let decorators: &[NodeId] = match tree.node(id) {
        Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. } => {
            decorator_list
        }
        _ => &[],
    };
    decorators
        .iter()
        .map(|&decorator| tree.line(decorator))
        .fold(tree.line(id), u32::min)
}

/// SHA-256 of whole source lines, `first` through `last`, one-based.
fn digest(lines: &[&str], first: u32, last: u32) -> Option<[u8; 32]> {
    let range = (first as usize).checked_sub(1)?..last as usize;
    Some(Sha256::digest(lines.get(range)?.join("\n")).into())
}

#[cfg(test)]
mod tests {
    use super::{MemberSource::*, *};
    use crate::{lower::lower_module, parse_module};

    const SOURCE: &str = r#"class Finder:

    """Doc."""

    ORIGIN = "x"

    @staticmethod
    def find(name):
        return name

    # Not part of a member.
    @property
    def cached(self):
        return self._cached

    @cached.setter
    def cached(self, value):
        self._cached = value
"#;

    /// `tools/gen_intrinsics.py` computed these digests from `SOURCE`, so the
    /// two implementations check each other.
    #[rustfmt::skip]
    const RECEIPT: PinnedClassReceipt = PinnedClassReceipt {
        class: RuntimeCallable::molt_importlib_path_finder_type,
        module: "pinned", qualname: "Finder", release: "3.15.2", minor: 15,
        header: [0x06, 0x0e, 0xc3, 0x64, 0xfd, 0x21, 0x60, 0xe9, 0x51, 0x3c, 0xd0, 0x2c, 0x42, 0x54, 0xbc, 0xf8, 0xc3, 0x5e, 0xfc, 0x25, 0x37, 0x04, 0x9e, 0x80, 0x45, 0xb3, 0x54, 0xf2, 0x53, 0x0e, 0x65, 0xd5],
        members: &[
            PinnedMember { name: "__doc__", source: Pinned, digest: [0xe9, 0x28, 0xe2, 0xf7, 0xd0, 0xb2, 0x62, 0x4c, 0x53, 0x55, 0x81, 0x64, 0x05, 0xd7, 0x47, 0x3d, 0xba, 0x7e, 0x17, 0xaa, 0xaf, 0xee, 0x50, 0x7b, 0x3d, 0xde, 0xe7, 0x14, 0x2a, 0x72, 0xa4, 0x93] },
            PinnedMember { name: "ORIGIN", source: Pinned, digest: [0x1c, 0xa5, 0x37, 0x13, 0x0e, 0x58, 0x5f, 0x19, 0x23, 0xeb, 0x0c, 0x7d, 0xc6, 0xf7, 0xef, 0x37, 0x67, 0xf9, 0x9d, 0xfd, 0x09, 0x77, 0xfb, 0x58, 0xeb, 0xf7, 0x90, 0x6e, 0x65, 0x36, 0x48, 0x9c] },
            PinnedMember { name: "find", source: Native, digest: [0xd7, 0xd9, 0x69, 0x4a, 0xfa, 0x67, 0xf9, 0x53, 0x3b, 0xaa, 0xeb, 0x9f, 0xcb, 0x4c, 0x59, 0xce, 0x79, 0xb8, 0xc1, 0x6f, 0x45, 0x1f, 0x5e, 0x5e, 0x9a, 0xa4, 0x59, 0x92, 0x15, 0xc4, 0xad, 0x58] },
            PinnedMember { name: "cached", source: Native, digest: [0x77, 0x49, 0x66, 0xed, 0x11, 0xb9, 0x71, 0xc4, 0x7b, 0x9f, 0xa4, 0x22, 0x01, 0x70, 0x69, 0xb6, 0x24, 0x24, 0x59, 0x28, 0x2e, 0x88, 0x88, 0x28, 0x8f, 0xce, 0x03, 0xea, 0xa3, 0xc3, 0xb1, 0xe3] },
            PinnedMember { name: "cached", source: Native, digest: [0x55, 0x54, 0x72, 0xd1, 0x8b, 0xac, 0xe7, 0x5e, 0xcb, 0xcc, 0x62, 0x95, 0xfb, 0x92, 0x89, 0x9c, 0xb7, 0x93, 0xb8, 0x86, 0xf8, 0xf9, 0x5a, 0xc0, 0x82, 0xc4, 0x21, 0x8d, 0x3a, 0xe0, 0xdc, 0x3c] },
        ],
    };

    fn resolve(source: &str) -> Result<Vec<MemberSource>, String> {
        let target = TargetMinor::Py315;
        let parsed = parse_module(source, target).unwrap();
        let tree = lower_module(parsed.parsed.syntax(), source, target);
        let admitted = admit(&[RECEIPT], &tree, source, "pinned", target);
        let mut classes = admitted.map_err(|refusal| refusal.to_string())?;
        assert_eq!(classes.len(), 1);
        let class = classes.remove(0).1;
        assert_eq!(class.class, RECEIPT.class);
        Ok(class
            .members
            .into_iter()
            .map(|(_, source)| source)
            .collect())
    }

    #[test]
    fn a_pinned_class_with_a_changed_member_is_refused() {
        assert_eq!(
            resolve(SOURCE).unwrap(),
            [Pinned, Pinned, Native, Native, Native]
        );
        let refused = |source: String, what: &str| {
            assert_ne!(source, SOURCE);
            assert_eq!(
                resolve(&source).unwrap_err(),
                format!(
                    "pinned.Finder: {what} is not in the native class receipt for CPython 3.15.2"
                )
            );
        };
        refused(
            SOURCE.replace("return name", "return None"),
            "member 'find'",
        );
        // A decorator is part of its member.
        refused(
            SOURCE.replace("@staticmethod", "@classmethod"),
            "member 'find'",
        );
        refused(SOURCE.replace("\"x\"", "\"y\""), "member 'ORIGIN'");
        refused(
            SOURCE.replace("class Finder:", "class Finder(Base):"),
            "the class header",
        );
        refused(
            format!("{SOURCE}\n    def discover(self):\n        pass\n"),
            "member 'discover'",
        );
        let setter = SOURCE.find("    @cached.setter").unwrap();
        refused(SOURCE[..setter].to_owned(), "member 'cached'");
        refused(
            SOURCE.replace("class Finder", "class Other"),
            "the class header",
        );
    }
}
