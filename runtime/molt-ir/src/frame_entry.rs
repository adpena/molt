//! Logical frame shapes and reservation sizes.
//! A target computes physical arena occupancy only when it lowers an entry.

/// Bits 0..32 of a `trace_enter_slot` value: the frame's home count.
pub const FRAME_ENTRY_HOMES_MASK: i64 = 0xffff_ffff;
/// Set in a `trace_enter_slot` value when the frame clears its slots last to
/// first (CPython 3.14 and later; molt-runtime `FramePolicy::descending`).
pub const FRAME_ENTRY_DESCENDING: i64 = 1 << 32;
/// The `trace_enter_slot` value of a stateful activation's entry (a
/// generator, coroutine or async-generator poll): it links its task's
/// persistent record, whose bindings live in the task payload.
pub const FRAME_ENTRY_STATEFUL: i64 = 1 << 33;

/// What a synchronous frame entry declares: the `trace_enter_slot` value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameShape {
    pub homes: u32,
    pub descending: bool,
}

impl FrameShape {
    /// Decode a `trace_enter_slot` value.
    pub const fn from_entry_value(value: i64) -> Self {
        Self {
            homes: (value & FRAME_ENTRY_HOMES_MASK) as u32,
            descending: value & FRAME_ENTRY_DESCENDING != 0,
        }
    }

    pub const fn entry_value(self) -> i64 {
        self.homes as i64
            | if self.descending {
                FRAME_ENTRY_DESCENDING
            } else {
                0
            }
    }
}

/// How a compiled frame entry links its record: the decoded
/// `trace_enter_slot` value. An entry with no value is runtime-linked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameEntryKind {
    /// A synchronous function pushes and pops an arena record inline.
    Synchronous(FrameShape),
    /// A stateful activation links and unlinks its task's persistent record.
    Stateful,
}

impl FrameEntryKind {
    pub const fn from_entry_value(value: i64) -> Self {
        if value & FRAME_ENTRY_STATEFUL != 0 {
            Self::Stateful
        } else {
            Self::Synchronous(FrameShape::from_entry_value(value))
        }
    }

    /// The synchronous shape, or `None` for a stateful entry.
    pub const fn shape(self) -> Option<FrameShape> {
        match self {
            Self::Synchronous(shape) => Some(shape),
            Self::Stateful => None,
        }
    }
}

/// The virtual frames and homes concurrently live at a point in a region.
/// The executing thread already accounts for the physical ancestors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FramePrefix {
    pub homes: u32,
    pub depth: u32,
}

impl FramePrefix {
    pub fn enter(self, shape: FrameShape) -> Option<Self> {
        Some(Self {
            homes: self.homes.checked_add(shape.homes)?,
            depth: self.depth.checked_add(1)?,
        })
    }

    pub const fn is_well_formed(self) -> bool {
        self.depth != 0 || self.homes == 0
    }
}

/// Conditions a frame guard checks before the fast path can enter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FrameAdmission {
    pub reservation: FramePrefix,
    /// The logical exception level may elide its physical record.
    pub virtual_exception_level: bool,
    /// A region entry already checked this callable and code slot.
    pub callable_admitted: bool,
}

impl FrameAdmission {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Move just the thread-state requirements to the enclosing guard.
    pub fn take_thread_requirements(&mut self) -> Option<(FramePrefix, bool)> {
        self.reservation.is_well_formed().then(|| {
            (
                std::mem::take(&mut self.reservation),
                std::mem::take(&mut self.virtual_exception_level),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_entry_value_names_a_stateful_entry_apart_from_every_shape() {
        assert_eq!(
            FrameEntryKind::from_entry_value(FRAME_ENTRY_STATEFUL),
            FrameEntryKind::Stateful
        );
        for shape in [
            FrameShape {
                homes: 0,
                descending: false,
            },
            FrameShape {
                homes: u32::MAX,
                descending: true,
            },
        ] {
            assert_eq!(
                FrameEntryKind::from_entry_value(shape.entry_value()),
                FrameEntryKind::Synchronous(shape)
            );
        }
    }

    #[test]
    fn an_entry_value_round_trips_the_frame_shape() {
        for shape in [
            FrameShape {
                homes: 0,
                descending: false,
            },
            FrameShape {
                homes: 5,
                descending: true,
            },
            FrameShape {
                homes: u32::MAX,
                descending: true,
            },
        ] {
            assert!(shape.entry_value() >= 0);
            assert_eq!(FrameShape::from_entry_value(shape.entry_value()), shape);
        }
    }

    #[test]
    fn a_prefix_counts_homes_and_frames_before_the_next_entry() {
        let prefix = FramePrefix::default()
            .enter(FrameShape {
                homes: 3,
                descending: true,
            })
            .unwrap()
            .enter(FrameShape {
                homes: 0,
                descending: false,
            })
            .unwrap();
        assert_eq!(prefix, FramePrefix { homes: 3, depth: 2 });
        assert!(prefix.is_well_formed());
        assert!(FramePrefix::default().is_well_formed());
        assert!(!FramePrefix { homes: 3, depth: 0 }.is_well_formed());
        assert!(
            prefix
                .enter(FrameShape {
                    homes: u32::MAX,
                    descending: false
                })
                .is_none()
        );
    }
}
