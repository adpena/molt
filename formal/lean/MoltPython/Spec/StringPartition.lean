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
