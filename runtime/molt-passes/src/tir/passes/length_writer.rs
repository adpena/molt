//! Length-writer facts for loop passes (`04_L4-loops.md`, 10.3 premise 4).
//!
//! MemorySSA is the one authority for "which write does this read see". A
//! length fact proved at a witness (a `len` read, or the allocation that fixed
//! the length) holds at an access when the memory version the access observes
//! is defined at the witness or before it on every path. Then no op that may
//! write container storage lies between them: such an op is a MemorySSA def,
//! or reaches the access through a phi placed below the witness. The witness
//! itself writes no length, so a version it defines is safe.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};

use crate::tir::blocks::BlockId;
use crate::tir::dominators::DominatorTree;
use crate::tir::function::TirFunction;
use crate::tir::values::ValueId;

use super::alias_analysis::MemRegion;
use super::memory_ssa::{LIVE_ON_ENTRY, MemAccess, MemVersion, MemorySsaResult};

/// Why a loop pass refused a fact. One closed enum, spelled like
/// `InlineWhyNot` (`04_L4-loops.md` 10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopFactRefusal {
    /// An op that may write the container's storage lies between the fact's
    /// witness and its use.
    LengthWriter { block: BlockId, op_idx: usize },
    /// Writers reach the use only through the merge at `block`.
    MergedWriter { block: BlockId },
    /// The witness or the use has no place in the memory graph.
    UnplacedWitness,
}

impl LoopFactRefusal {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::LengthWriter { .. } => "LengthWriter",
            Self::MergedWriter { .. } => "MergedWriter",
            Self::UnplacedWitness => "UnplacedWitness",
        }
    }
}

/// Where a memory version is defined.
#[derive(Clone, Copy)]
enum VersionPoint {
    Entry,
    Phi(BlockId),
    Op(BlockId, usize),
}

fn version_point(memory: &MemorySsaResult, version: MemVersion) -> Option<VersionPoint> {
    if version == LIVE_ON_ENTRY {
        return Some(VersionPoint::Entry);
    }
    match memory.access(version)? {
        MemAccess::Def { block, op_idx, .. } => Some(VersionPoint::Op(*block, *op_idx)),
        MemAccess::Phi { block, .. } => Some(VersionPoint::Phi(*block)),
        MemAccess::Use { .. } => None,
    }
}

/// True when `point` is op `at` or precedes it on every path.
fn at_or_before_witness(
    dominators: &DominatorTree,
    point: VersionPoint,
    at: (BlockId, usize),
) -> bool {
    match point {
        VersionPoint::Entry => true,
        VersionPoint::Phi(block) => dominators.dominates(block, at.0),
        VersionPoint::Op(block, op_idx) if block == at.0 => op_idx <= at.1,
        VersionPoint::Op(block, _) => dominators.dominates(block, at.0),
    }
}

/// The memory version the op at `site` observes: a use's reaching def, or the
/// version a def consumes.
fn observed_version(memory: &MemorySsaResult, site: (BlockId, usize)) -> Option<MemVersion> {
    if let Some(version) = memory.reaching_def_for_use(site.0, site.1) {
        return Some(version);
    }
    match memory.access(memory.def_at(site.0, site.1)?)? {
        MemAccess::Def { def_ver, .. } => Some(*def_ver),
        _ => None,
    }
}

/// Whether a length fact witnessed at `witness` still holds at `access`.
pub(crate) fn length_version_live(
    dominators: &DominatorTree,
    memory: &MemorySsaResult,
    witness: (BlockId, usize),
    access: (BlockId, usize),
) -> Result<(), LoopFactRefusal> {
    let observed = observed_version(memory, access).ok_or(LoopFactRefusal::UnplacedWitness)?;
    let point = version_point(memory, observed).ok_or(LoopFactRefusal::UnplacedWitness)?;
    if at_or_before_witness(dominators, point, witness) {
        return Ok(());
    }
    Err(name_writer(dominators, memory, observed, witness))
}

/// Name the def behind a refused version: the version's own def, or for a
/// phi the first def on an incoming chain that does not precede the witness.
fn name_writer(
    dominators: &DominatorTree,
    memory: &MemorySsaResult,
    version: MemVersion,
    witness: (BlockId, usize),
) -> LoopFactRefusal {
    let mut pending = vec![version];
    let mut seen = Vec::new();
    while let Some(version) = pending.pop() {
        if seen.contains(&version) || seen.len() >= 64 {
            continue;
        }
        seen.push(version);
        match memory.access(version) {
            Some(MemAccess::Def { block, op_idx, .. }) => {
                return LoopFactRefusal::LengthWriter {
                    block: *block,
                    op_idx: *op_idx,
                };
            }
            Some(MemAccess::Phi { incoming, .. }) => {
                pending.extend(
                    incoming
                        .iter()
                        .map(|(_, incoming)| *incoming)
                        .filter(|incoming| {
                            version_point(memory, *incoming).is_some_and(|point| {
                                !at_or_before_witness(dominators, point, witness)
                            })
                        }),
                );
            }
            _ => {}
        }
    }
    match version_point(memory, version) {
        Some(VersionPoint::Phi(block)) => LoopFactRefusal::MergedWriter { block },
        _ => LoopFactRefusal::UnplacedWitness,
    }
}

/// The first op in `blocks`, other than `skip`, that may write container
/// storage: a MemorySSA def whose region may alias `ContainerElement`.
pub(crate) fn first_container_writer(
    func: &TirFunction,
    memory: &MemorySsaResult,
    blocks: impl IntoIterator<Item = BlockId>,
    skip: (BlockId, usize),
) -> Option<(BlockId, usize)> {
    let mut blocks: Vec<BlockId> = blocks.into_iter().collect();
    blocks.sort_unstable_by_key(|block| block.0);
    blocks.into_iter().find_map(|block| {
        (0..func.block(block).ops.len()).find_map(|op_idx| {
            let version = memory.def_at(block, op_idx)?;
            let Some(MemAccess::Def { region, .. }) = memory.access(version) else {
                return None;
            };
            ((block, op_idx) != skip && region.may_alias(&MemRegion::ContainerElement))
                .then_some((block, op_idx))
        })
    })
}

/// Record a refusal in `tir/loop_facts.txt` when TIR diagnostics are on.
pub(crate) fn report_refusal(
    environment: Option<&BackendEnvironment>,
    func: &TirFunction,
    fact: &str,
    value: ValueId,
    site: (BlockId, usize),
    refusal: LoopFactRefusal,
) {
    let Some(environment) = environment else {
        return;
    };
    if !environment.is_set(BackendEnv::TIR_DUMP) && !environment.is_set(BackendEnv::MOLT_DUMP_IR) {
        return;
    }
    let file = func.source_file.as_deref().unwrap_or(&func.name);
    let at = |(block, op_idx): (BlockId, usize)| {
        let line = func
            .block(block)
            .ops
            .get(op_idx)
            .and_then(|op| op.source_site())
            .map_or(0, |site| site.line);
        format!("{file}:{line}")
    };
    let writer = match refusal {
        LoopFactRefusal::LengthWriter { block, op_idx } => {
            let opcode = func.block(block).ops.get(op_idx).map(|op| op.opcode);
            format!(" ({opcode:?} at {})", at((block, op_idx)))
        }
        LoopFactRefusal::MergedWriter { block } => format!(" (merge at bb{})", block.0),
        LoopFactRefusal::UnplacedWitness => String::new(),
    };
    let _ = environment.debug_artifacts().append(
        "tir/loop_facts.txt",
        format!(
            "loop-facts: refused {fact} for v{} at {}: {}{writer}\n",
            value.0,
            at(site),
            refusal.as_str()
        ),
    );
}
