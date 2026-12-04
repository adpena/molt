import Lean.Data.Json

open Lean
namespace MoltStringPartition

abbrev Points := List Nat

def firstSplit (separator : Points) (source : Points) : Option (Points × Points) :=
  if source.take separator.length = separator then
    some ([], source.drop separator.length)
  else
    match source with
    | [] => none
    | x :: xs => (firstSplit separator xs).map fun (left, right) => (x :: left, right)

def splitAtFirstOrLast (reverse : Bool) (separator source : Points) :
    Option (Points × Points) :=
  if reverse then
    (firstSplit separator.reverse source.reverse).map fun (right, left) =>
      (left.reverse, right.reverse)
  else firstSplit separator source

theorem firstSplit_recombine (separator source left right : Points)
    (found : firstSplit separator source = some (left, right)) :
    source = left ++ separator ++ right := by
  induction source generalizing left right with
  | nil =>
    unfold firstSplit at found
    split at found
    · rename_i prefixEq
      injection found with pairEq
      cases pairEq
      simpa using congrArg (· ++ ([] : Points)) prefixEq
    · contradiction
  | cons x xs ih =>
    unfold firstSplit at found
    split at found
    · rename_i prefixEq
      injection found with pairEq
      cases pairEq
      exact (List.take_append_drop separator.length (x :: xs)).symm.trans
        (congrArg (· ++ (x :: xs).drop separator.length) prefixEq)
    · cases splitResult : firstSplit separator xs with
      | none => simp [splitResult] at found
      | some sides =>
        obtain ⟨prior, following⟩ := sides
        simp [splitResult] at found
        obtain ⟨hl, hr⟩ := found
        rw [← hl, ← hr, ih _ _ splitResult]
        rfl

theorem split_recombine (reverse : Bool) (separator source left right : Points)
    (found : splitAtFirstOrLast reverse separator source = some (left, right)) :
    source = left ++ separator ++ right := by
  cases reverse
  · exact firstSplit_recombine separator source left right found
  · unfold splitAtFirstOrLast at found
    simp only [ite_true] at found
    cases prior : firstSplit separator.reverse source.reverse with
    | none => simp [prior] at found
    | some both =>
      obtain ⟨lastRev, firstRev⟩ := both
      simp [prior] at found
      obtain ⟨hl, hr⟩ := found
      have assembled := congrArg List.reverse
        (firstSplit_recombine separator.reverse source.reverse lastRev firstRev prior)
      simpa [List.reverse_append, List.append_assoc, hl, hr] using assembled

inductive Piece where
  | receiver | separator | slice (points : Points)
  deriving DecidableEq

def pieces (reverse : Bool) (separator source : Points) : List Piece :=
  match splitAtFirstOrLast reverse separator source with
  | some (left, right) => [.slice left, .separator, .slice right]
  | none => if reverse then [.slice [], .slice [], .receiver] else [.receiver, .slice [], .slice []]

theorem found_reuses_separator (reverse : Bool) (separator source left right : Points)
    (found : splitAtFirstOrLast reverse separator source = some (left, right)) :
    (pieces reverse separator source)[1]? = some .separator := by
  simp [pieces, found]

def error (type message : String) : Json :=
  Json.mkObj [("error", toJson type), ("message", toJson message)]

def output (entry : Json) : Except String Json := do
  let source ← entry.getObjValAs? Points "source"
  let receiverSubclass ← entry.getObjValAs? Bool "receiver_subclass"
  let separatorSubclass ← entry.getObjValAs? Bool "separator_subclass"
  let direction ← entry.getObjValAs? String "op"
  let reverse ← match direction with
    | "partition" => pure false
    | "rpartition" => pure true
    | _ => throw "unknown partition operation"
  if !source.all (· ≤ 0x10ffff) then throw "invalid source code point"
  let kind ← entry.getObjValAs? String "separator_kind"
  if (kind == "none" || kind == "int") && !separatorSubclass then
    return error "TypeError" (if kind == "none" then "must be str, not NoneType" else "must be str, not int")
  if kind != "str" then throw "invalid separator kind"
  let separator ← entry.getObjValAs? Points "separator"
  if !separator.all (· ≤ 0x10ffff) then throw "invalid separator code point"
  if separator.isEmpty then return error "ValueError" "empty separator"
  let answer := pieces reverse separator source
  let exact := answer.map fun | .receiver => !receiverSubclass | .separator => !separatorSubclass | .slice _ => true
  let values := answer.map fun | .receiver => source | .separator => separator | .slice p => p
  return Json.mkObj [("values", toJson values), ("exact", toJson exact),
                     ("shares_separator", toJson (answer[1]? == some .separator)),
                     ("shares_receiver", toJson (answer[if reverse then 2 else 0]? == some .receiver)),
                     ("returned_exact_tuple", toJson true)]

def outputs (cases : List Json) : Except String (List Json) := cases.mapM output

end MoltStringPartition

namespace MoltStringPartition

theorem miss_reuses_receiver (reverse : Bool) (separator source : Points)
    (absent : splitAtFirstOrLast reverse separator source = none) :
    (pieces reverse separator source)[if reverse then 2 else 0]? = some .receiver := by
  cases reverse <;> simp [pieces, absent]

end MoltStringPartition

namespace MoltStringPartition

def occursAt (separator source : Points) (offset : Nat) : Prop :=
  (source.drop offset).take separator.length = separator

theorem firstSplit_earliest (separator source left right : Points)
    (found : firstSplit separator source = some (left, right)) :
    ∀ offset, offset < left.length → ¬ occursAt separator source offset := by
  induction source generalizing left right with
  | nil =>
    unfold firstSplit at found
    split at found
    · injection found with eq
      cases eq
      simp
    · contradiction
  | cons x xs ih =>
    unfold firstSplit at found
    split at found
    · injection found with eq
      cases eq
      simp
    · rename_i prefixDiff
      cases h : firstSplit separator xs with
      | none => simp [h] at found
      | some ps =>
        obtain ⟨before, after⟩ := ps
        simp [h] at found
        obtain ⟨hl, hr⟩ := found
        subst left
        subst right
        intro offset smaller
        cases offset with
        | zero => simpa [occursAt] using prefixDiff
        | succ n =>
          exact ih before after h n (by simpa using smaller)

theorem firstSplit_miss_iff (separator source : Points) (nonempty : separator ≠ []) :
    firstSplit separator source = none ↔ ∀ offset, ¬ occursAt separator source offset := by
  induction source with
  | nil => simp [firstSplit, occursAt, Ne.symm nonempty]
  | cons x xs ih =>
    unfold firstSplit
    split
    · rename_i prefixEq
      simp only [Option.some_ne_none, false_iff]
      intro every
      exact every 0 (by simpa [occursAt] using prefixEq)
    · rename_i prefixDiff
      cases splitResult : firstSplit separator xs with
      | none =>
        simp only [splitResult, Option.map_none, true_iff]
        intro offset
        cases offset with
        | zero => simpa [occursAt] using prefixDiff
        | succ n => exact (ih.mp splitResult) n
      | some sides =>
        simp only [splitResult, Option.map_some, Option.some_ne_none, false_iff]
        intro every
        have absent : firstSplit separator xs = none := ih.mpr (fun offset => every (offset + 1))
        rw [splitResult] at absent
        contradiction

/-- Direction changes only the interpretation of the input and output offset. -/
def occursFrom (reverse : Bool) (separator source : Points) (offset : Nat) : Prop :=
  if reverse then occursAt separator.reverse source.reverse offset
  else occursAt separator source offset

theorem split_nearest (reverse : Bool) (separator source left right : Points)
    (found : splitAtFirstOrLast reverse separator source = some (left, right)) :
    ∀ offset, offset < (if reverse then right else left).length →
      ¬ occursFrom reverse separator source offset := by
  cases reverse
  · exact firstSplit_earliest separator source left right found
  · unfold splitAtFirstOrLast at found
    simp only [ite_true] at found
    cases prior : firstSplit separator.reverse source.reverse with
    | none => simp [prior] at found
    | some both =>
      obtain ⟨lastRev, firstRev⟩ := both
      simp [prior] at found
      obtain ⟨hl, hr⟩ := found
      subst left
      subst right
      simpa [occursFrom] using
        firstSplit_earliest separator.reverse source.reverse lastRev firstRev prior

theorem split_miss_iff (reverse : Bool) (separator source : Points) (nonempty : separator ≠ []) :
    splitAtFirstOrLast reverse separator source = none ↔
      ∀ offset, ¬ occursFrom reverse separator source offset := by
  cases reverse
  · exact firstSplit_miss_iff separator source nonempty
  · have nonemptyRev : separator.reverse ≠ [] := by simpa using nonempty
    simp only [splitAtFirstOrLast, occursFrom, ite_true]
    rw [Option.map_eq_none_iff]
    exact firstSplit_miss_iff separator.reverse source.reverse nonemptyRev

end MoltStringPartition

namespace MoltStringPartition

theorem occursAt_of_recombined (separator before suffix : Points) :
    occursAt separator (before ++ separator ++ suffix) before.length := by
  simp [occursAt, List.append_assoc]

theorem split_occurs_at_result (reverse : Bool) (separator source left right : Points)
    (found : splitAtFirstOrLast reverse separator source = some (left, right)) :
    occursFrom reverse separator source (if reverse then right else left).length := by
  have assembled := split_recombine reverse separator source left right found
  cases reverse
  · simpa [occursFrom, assembled] using occursAt_of_recombined separator left right
  · simpa [occursFrom, assembled, List.reverse_append, List.append_assoc] using
      occursAt_of_recombined separator.reverse right.reverse left.reverse

/-- An independently established candidate offset must agree with the reference search.
This works for either direction; a reverse offset is measured from the end. -/
theorem split_accepts_nearest_offset (reverse : Bool) (separator source : Points)
    (nonempty : separator ≠ []) (offset : Nat) (hit : occursFrom reverse separator source offset)
    (near : ∀ earlier, earlier < offset → ¬ occursFrom reverse separator source earlier) :
    ∃ left right, splitAtFirstOrLast reverse separator source = some (left, right) ∧
      (if reverse then right else left).length = offset := by
  cases h : splitAtFirstOrLast reverse separator source with
  | none => exact False.elim ((split_miss_iff reverse separator source nonempty).mp h offset hit)
  | some sides =>
    obtain ⟨left, right⟩ := sides
    refine ⟨left, right, rfl, ?_⟩
    have matchAtResult := split_occurs_at_result reverse separator source left right h
    have noEarlier := split_nearest reverse separator source left right h
    rcases Nat.lt_trichotomy (if reverse then right else left).length offset with earlier | eq | later
    · exact False.elim (near _ earlier matchAtResult)
    · exact eq
    · exact False.elim (noEarlier offset later hit)

end MoltStringPartition
