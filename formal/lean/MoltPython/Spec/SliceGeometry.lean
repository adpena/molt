/-! Shared finite slice geometry after index arguments are converted. -/
set_option autoImplicit false

namespace MoltPython.Spec.SliceGeometry

structure Slice where
  start : Option Int
  stop : Option Int
  step : Int

structure Normalized where
  start : Int
  stop : Int
  step : Int

private def clip (n : Int) (backwards : Bool) (value : Int) : Int :=
  let translated := if value < 0 then value + n else value
  if backwards then min (n-1) (max (-1) translated)
  else min n (max 0 translated)

def normalize (size : Nat) (spec : Slice) : Normalized :=
  let n := Int.ofNat size
  let backwards := spec.step < 0
  let start := (spec.start.map (clip n backwards)).getD (if backwards then n-1 else 0)
  let stop := (spec.stop.map (clip n backwards)).getD (if backwards then -1 else n)
  ⟨start, stop, spec.step⟩

def wholeForward (size : Nat) (s : Normalized) : Bool :=
  s.step == 1 && s.start == 0 && s.stop == Int.ofNat size

def selected (size : Nat) (s : Normalized) : List Nat :=
  let backwards := s.step < 0
  let raw := List.range size
  let ordered := if backwards then raw.reverse else raw
  ordered.filter fun value =>
    let index := Int.ofNat value
    if backwards then index ≤ s.start && index > s.stop && (s.start-index) % (-s.step) == 0
    else index ≥ s.start && index < s.stop && (index-s.start) % s.step == 0

theorem wholeForward_selects_all (size : Nat) (s : Normalized)
    (whole : wholeForward size s = true) : selected size s = List.range size := by
  simp [wholeForward] at whole
  obtain ⟨⟨byStep, byStart⟩, byStop⟩ := whole
  have shape : s = ⟨0, Int.ofNat size, 1⟩ := by
    cases s
    simp_all
  rw [shape]
  simp [selected, List.filter_eq_self]

def positions (size : Nat) (spec : Slice) : List Nat :=
  selected size (normalize size spec)

end MoltPython.Spec.SliceGeometry
