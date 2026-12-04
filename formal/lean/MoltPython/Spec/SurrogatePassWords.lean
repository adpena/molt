import MoltPython.Spec.AlignedTextSearch
import Lean.Data.Json

namespace MoltPython.EncodedText.SurrogatePass

abbrev CodePoint := Fin 0x110000

def word (cp : CodePoint) : List Nat :=
  let n := cp.val
  if n < 128 then [n]
  else if n < 2048 then [192 + n / 64, 128 + n % 64]
  else if n < 65536 then [224 + n / 4096, 128 + n / 64 % 64, 128 + n % 64]
  else [240 + n / 262144, 128 + n / 4096 % 64, 128 + n / 64 % 64, 128 + n % 64]

def lead (byte : Nat) : Prop := byte < 128 ∨ 192 ≤ byte

def width (head : Nat) : Nat :=
  if head < 128 then 1 else if head < 224 then 2 else if head < 240 then 3 else 4

theorem word_shape (cp : CodePoint) :
    ∃ first tail, word cp = first :: tail ∧ lead first ∧ ∀ byte ∈ tail, ¬ lead byte := by
  unfold word
  dsimp only
  split
  · rename_i a
    exact ⟨cp.val, [], rfl, Or.inl a, by simp⟩
  · split
    · refine ⟨_, _, rfl, Or.inr (by omega), ?_⟩
      intro b member
      simp only [List.mem_singleton] at member
      subst b
      simp only [lead]
      omega
    · split
      · refine ⟨_, _, rfl, Or.inr (by omega), ?_⟩
        intro b member
        simp only [List.mem_cons, List.mem_nil_iff, or_false] at member
        rcases member with e | e <;> subst b <;> simp only [lead] <;> omega
      · refine ⟨_, _, rfl, Or.inr (by omega), ?_⟩
        intro b member
        simp only [List.mem_cons, List.mem_nil_iff, or_false] at member
        rcases member with e | e | e <;> subst b <;> simp only [lead] <;> omega

theorem width_of_word (cp : CodePoint) (first : Nat) (tail : List Nat)
    (shape : word cp = first :: tail) : width first = (word cp).length := by
  have bounded := cp.isLt
  by_cases a : cp.val < 128
  · simp [word, a] at shape
    rcases shape with ⟨headEq, _⟩
    subst first
    simp [word, a, width]
  · by_cases b : cp.val < 2048
    · simp [word, a, b] at shape
      rcases shape with ⟨headEq, _⟩
      subst first
      have gate : 192 + cp.val / 64 < 224 := by omega
      have no : ¬ 192 + cp.val / 64 < 128 := by omega
      simp [word, a, b, width, gate, no]
    · by_cases c : cp.val < 65536
      · simp [word, a, b, c] at shape
        rcases shape with ⟨headEq, _⟩
        subst first
        have no₁ : ¬ 224 + cp.val / 4096 < 128 := by omega
        have no₂ : ¬ 224 + cp.val / 4096 < 224 := by omega
        have yes : 224 + cp.val / 4096 < 240 := by omega
        simp [word, a, b, c, width, no₁, no₂, yes]
      · simp [word, a, b, c] at shape
        rcases shape with ⟨headEq, _⟩
        subst first
        have no₁ : ¬ 240 + cp.val / 262144 < 128 := by omega
        have no₂ : ¬ 240 + cp.val / 262144 < 224 := by omega
        have no₃ : ¬ 240 + cp.val / 262144 < 240 := by omega
        simp [word, a, b, c, width, no₁, no₂, no₃]

def decode (bytes : List Nat) : Nat :=
  match bytes with
  | [a] => a
  | [a,b] => (a - 192) * 64 + (b - 128)
  | [a,b,c] => (a - 224) * 4096 + (b - 128) * 64 + (c - 128)
  | [a,b,c,d] => (a - 240) * 262144 + (b - 128) * 4096 + (c - 128) * 64 + (d - 128)
  | _ => 0

set_option maxRecDepth 4096 in
theorem decode_word (cp : CodePoint) : decode (word cp) = cp.val := by
  unfold word
  dsimp only
  split
  · rfl
  · split
    · change (192 + cp.val / 64 - 192) * 64 + (128 + cp.val % 64 - 128) = cp.val
      simp only [Nat.add_sub_cancel_left]
      omega
    · split
      · change (224 + cp.val / 4096 - 224) * 4096 +
          (128 + cp.val / 64 % 64 - 128) * 64 + (128 + cp.val % 64 - 128) = cp.val
        simp only [Nat.add_sub_cancel_left]
        omega
      · change (240 + cp.val / 262144 - 240) * 262144 +
          (128 + cp.val / 4096 % 64 - 128) * 4096 +
          (128 + cp.val / 64 % 64 - 128) * 64 + (128 + cp.val % 64 - 128) = cp.val
        simp only [Nat.add_sub_cancel_left]
        omega

theorem unique_head (left right : CodePoint) (tailLeft tailRight : List Nat)
    (equal : word left ++ tailLeft = word right ++ tailRight) : left = right := by
  obtain ⟨b, i, hl, _, _⟩ := word_shape left
  obtain ⟨c, j, hr, _, _⟩ := word_shape right
  have bEq : b = c := by
    have congr := congrArg List.head? equal
    simp [hl, hr] at congr
    exact congr
  have widthEq : (word left).length = (word right).length :=
    (width_of_word left b i hl).symm.trans (bEq ▸ (width_of_word right c j hr))
  have wordsEqual : word left = word right := by
    have takeEq := congrArg (List.take (word left).length) equal
    change (word left ++ tailLeft).take (word left).length =
      (word right ++ tailRight).take (word left).length at takeEq
    rw [List.take_left, widthEq, List.take_left] at takeEq
    exact takeEq
  apply Fin.ext
  rw [← decode_word left, ← decode_word right, wordsEqual]

theorem word_octets (cp : CodePoint) (byte : Nat) (inside : byte ∈ word cp) :
    byte < 256 := by
  have bounded := cp.isLt
  unfold word at inside
  dsimp only at inside
  split at inside
  · simp only [List.mem_singleton] at inside
    omega
  · split at inside
    · simp only [List.mem_cons, List.mem_nil_iff, or_false] at inside
      rcases inside with e | e <;> subst byte <;> omega
    · split at inside
      · simp only [List.mem_cons, List.mem_nil_iff, or_false] at inside
        rcases inside with e | e | e <;> subst byte <;> omega
      · simp only [List.mem_cons, List.mem_nil_iff, or_false] at inside
        rcases inside with e | e | e | e <;> subst byte <;> omega

def alphabet : Alphabet CodePoint Nat where
  word := word
  lead := lead
  markedWord := word_shape
  uniqueHead := unique_head

open Lean

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM fun input => do
  let points ← input.getObjValAs? (List Nat) "points"
  let valid ← points.mapM fun point =>
    if bound : point < 0x110000 then pure (⟨point, bound⟩ : CodePoint)
    else throw "invalid Python code point"
  pure (toJson (alphabet.encode valid))

end MoltPython.EncodedText.SurrogatePass
