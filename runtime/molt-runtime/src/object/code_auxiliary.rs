use crate::builtins::types::dataclasses::InitPlan;
use crate::{PyToken, inc_ref_bits};
use molt_codegen_abi::CodePayloadSlot;
use std::sync::{Arc, Weak};

/// Source-built C extensions may construct code metadata for inspection, but
/// only a Molt declaration owns an executable entry and frame plan.
pub(crate) struct InspectionArtifact {
    pub bytecode: u64,
    pub consts: u64,
    pub exceptiontable: u64,
    pub flags: i32,
    pub stacksize: i32,
}

impl InspectionArtifact {
    fn owned_values(&self) -> [u64; 3] {
        [self.bytecode, self.consts, self.exceptiontable]
    }
}

pub(crate) enum CodeAuxiliary {
    Dataclass(InitPlan),
    Inspection(InspectionArtifact),
    FrameLayout,
}

impl CodeAuxiliary {
    fn owned_values(&self) -> [u64; 3] {
        match self {
            Self::Dataclass(_) | Self::FrameLayout => [0; 3],
            Self::Inspection(artifact) => artifact.owned_values(),
        }
    }
}

unsafe fn slot(code: *mut u8) -> *mut *const CodeAuxiliary {
    unsafe { CodePayloadSlot::Auxiliary.address(code).cast() }
}

/// One immutable lexical publishing lifetime. The cache holds a weak witness,
/// so it cannot keep the Python code alive or match a reused code address.
pub(crate) struct CodeLayoutLifetime(Weak<CodeAuxiliary>);

impl CodeLayoutLifetime {
    pub(crate) fn admit(py: &PyToken<'_>, code: *mut u8) -> Option<Self> {
        let field = unsafe { slot(code) };
        let mut owner = unsafe { field.read() };
        if owner.is_null() {
            unsafe { publish(py, code, CodeAuxiliary::FrameLayout) };
            owner = unsafe { field.read() };
        }
        if !matches!(unsafe { owner.as_ref() }, Some(CodeAuxiliary::FrameLayout)) {
            return None;
        }
        let strong = unsafe {
            Arc::increment_strong_count(owner);
            Arc::from_raw(owner)
        };
        Some(Self(Arc::downgrade(&strong)))
    }

    pub(crate) fn matches(&self, code: *mut u8) -> bool {
        std::ptr::eq(unsafe { slot(code).read() }, self.0.as_ptr())
    }
}

pub(super) unsafe fn invalidate_frame_layout(code: *mut u8) {
    let field = unsafe { slot(code) };
    let owner = unsafe { field.read() };
    if matches!(unsafe { owner.as_ref() }, Some(CodeAuxiliary::FrameLayout)) {
        unsafe {
            field.write(std::ptr::null());
            drop(Arc::from_raw(owner));
        }
    }
}

/// The borrowed metadata is immutable and cannot outlive the live code owner.
pub(crate) unsafe fn inspection(code: *mut u8) -> Option<&'static InspectionArtifact> {
    match unsafe { (*slot(code)).as_ref() } {
        Some(CodeAuxiliary::Inspection(artifact)) => Some(artifact),
        _ => None,
    }
}

pub(crate) unsafe fn initializer(code: *mut u8) -> Option<&'static InitPlan> {
    match unsafe { (*slot(code)).as_ref() } {
        Some(CodeAuxiliary::Dataclass(plan)) => Some(plan),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) unsafe fn share_owner(code: *mut u8) -> Arc<CodeAuxiliary> {
    let owner = unsafe { slot(code).read() };
    assert!(!owner.is_null());
    unsafe {
        Arc::increment_strong_count(owner);
        Arc::from_raw(owner)
    }
}

pub(crate) unsafe fn publish(py: &PyToken<'_>, code: *mut u8, contents: CodeAuxiliary) {
    unsafe { invalidate_frame_layout(code) };
    let slot = unsafe { slot(code) };
    assert!(
        unsafe { slot.read() }.is_null(),
        "code auxiliary already published"
    );
    let owned = contents.owned_values();
    let owner = Arc::into_raw(Arc::new(contents));
    for bits in owned.into_iter().filter(|bits| *bits != 0) {
        inc_ref_bits(py, bits);
    }
    unsafe {
        slot.write(owner);
        super::gc::gc_track_owned_references(py, code, &owned);
    }
}

pub(crate) unsafe fn clone_into(py: &PyToken<'_>, source: *mut u8, target: *mut u8) {
    let owner = unsafe { slot(source).read() };
    let Some(contents) = (unsafe { owner.as_ref() }) else {
        return;
    };
    let owned = contents.owned_values();
    for bits in owned.into_iter().filter(|bits| *bits != 0) {
        inc_ref_bits(py, bits);
    }
    unsafe {
        Arc::increment_strong_count(owner);
        slot(target).write(owner);
        super::gc::gc_track_owned_references(py, target, &owned);
    }
}

pub(crate) unsafe fn visit(code: *mut u8, mut edge: impl FnMut(u64)) {
    if let Some(owner) = unsafe { (*slot(code)).as_ref() } {
        for bits in owner.owned_values().into_iter().filter(|bits| *bits != 0) {
            edge(bits);
        }
    }
}

pub(crate) unsafe fn detach(code: *mut u8, mut edge: impl FnMut(u64)) {
    let owner = unsafe { slot(code).replace(std::ptr::null()) };
    if !owner.is_null() {
        let owner = unsafe { Arc::from_raw(owner) };
        for bits in owner.owned_values().into_iter().filter(|bits| *bits != 0) {
            edge(bits);
        }
    }
}
