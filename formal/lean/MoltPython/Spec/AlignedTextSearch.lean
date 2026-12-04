import Lean

/-!
A reusable refinement boundary for substring search over serialized text.
The direct matcher only needs a nonempty independently-decipherable codeword
format whose leading byte never occurs inside another codeword.
This file does not assert that any concrete byte encoder satisfies these laws.
-/
namespace MoltPython.EncodedText

structure Alphabet (Symbol Byte : Type) where
  word : Symbol → List Byte
  lead : Byte → Prop
  markedWord : ∀ symbol, ∃ first tail, word symbol = first :: tail ∧
    lead first ∧ ∀ byte ∈ tail, ¬ lead byte
  uniqueHead : ∀ left right suffixLeft suffixRight,
    word left ++ suffixLeft = word right ++ suffixRight → left = right

namespace Alphabet

variable {Symbol Byte : Type} (a : Alphabet Symbol Byte)

def encode : List Symbol → List Byte
  | [] => []
  | symbol :: rest => a.word symbol ++ encode rest

theorem encode_append (left right : List Symbol) :
    a.encode (left ++ right) = a.encode left ++ a.encode right := by
  induction left with
  | nil => rfl
  | cons head tail ih =>
    simp [encode, ih, List.append_assoc]

theorem leading_byte_at_boundary (source : List Symbol) (offset : Nat) (byte : Byte)
    (atByte : (a.encode source)[offset]? = some byte) (lead : a.lead byte) :
    ∃ before after, source = before ++ after ∧ offset = (a.encode before).length := by
  induction source generalizing offset with
  | nil => simp [encode] at atByte
  | cons head tail ih =>
    by_cases inHead : offset < (a.word head).length
    · have within := atByte
      simp only [encode, List.getElem?_append_left inHead] at within
      obtain ⟨first, rest, wordEq, _, noLead⟩ := a.markedWord head
      cases offset with
      | zero => exact ⟨[], head :: tail, rfl, rfl⟩
      | succ n =>
        rw [wordEq] at within
        simp only [List.getElem?_cons_succ] at within
        exact False.elim (noLead byte (List.mem_of_getElem? within) lead)
    · have outside := atByte
      have past : (a.word head).length ≤ offset := Nat.le_of_not_gt inHead
      simp only [encode, List.getElem?_append_right past] at outside
      obtain ⟨before, after, split, distance⟩ := ih _ outside
      refine ⟨head :: before, after, ?_, ?_⟩
      · simp [split]
      · simp only [encode, List.length_append]
        omega

theorem encode_prefix_reflect (needle haystack : List Symbol) (trailing : List Byte)
    (prefixEq : a.encode haystack = a.encode needle ++ trailing) :
    ∃ after, haystack = needle ++ after := by
  induction needle generalizing haystack trailing with
  | nil => exact ⟨haystack, rfl⟩
  | cons token tokens ih =>
    cases haystack with
    | nil =>
      obtain ⟨first, rest, shape, _, _⟩ := a.markedWord token
      simp [encode, shape] at prefixEq
    | cons item items =>
      simp only [encode, List.append_assoc] at prefixEq
      have headEq := a.uniqueHead item token (a.encode items) (a.encode tokens ++ trailing) prefixEq
      subst item
      have bodyEq : a.encode items = a.encode tokens ++ trailing := List.append_cancel_left prefixEq
      obtain ⟨after, tailEq⟩ := ih items trailing bodyEq
      exact ⟨after, by simp [tailEq]⟩

theorem encoded_match_needs_boundary (source needle : List Symbol) (offset : Nat)
    (hasNeedle : needle ≠ []) :
    (∃ before after : List Byte, a.encode source = before ++ a.encode needle ++ after ∧
      before.length = offset) ↔
      ∃ before after : List Symbol, source = before ++ needle ++ after ∧
        (a.encode before).length = offset := by
  constructor
  · rintro ⟨rawBefore, rawAfter, hb, lengthEq⟩
    have firstLead : ∃ b rest, a.encode needle = b :: rest ∧ a.lead b := by
      cases needle with
      | nil => contradiction
      | cons item items =>
        obtain ⟨h, t, eq, marked, _⟩ := a.markedWord item
        exact ⟨h, t ++ a.encode items, by simp [encode, eq], marked⟩
    obtain ⟨byte, tail, codeEq, lead⟩ := firstLead
    have atByte : (a.encode source)[offset]? = some byte := by
      rw [← lengthEq, hb, codeEq]
      simp [List.append_assoc]
    obtain ⟨before, later, shape, offsetEq⟩ := a.leading_byte_at_boundary source offset byte atByte lead
    have aligned := hb
    rw [shape, a.encode_append] at aligned
    have tailEq := congrArg (fun s : List Byte => s.drop (a.encode before).length) aligned
    have lengths : (a.encode before).length = rawBefore.length := offsetEq.symm.trans lengthEq.symm
    have suffixMatch : a.encode later = a.encode needle ++ rawAfter := by
      change (a.encode before ++ a.encode later).drop (a.encode before).length =
        (rawBefore ++ a.encode needle ++ rawAfter).drop (a.encode before).length at tailEq
      rw [List.drop_left, lengths, List.append_assoc, List.drop_left] at tailEq
      exact tailEq
    obtain ⟨after, restEq⟩ := a.encode_prefix_reflect needle later rawAfter suffixMatch
    exact ⟨before, after, by simp [shape, restEq, List.append_assoc], offsetEq.symm⟩
  · rintro ⟨before, after, shape, offsetEq⟩
    exact ⟨a.encode before, a.encode after, by simp [shape, encode_append], offsetEq⟩

theorem encoded_offsets_strict (source : List Symbol) (left right : Nat)
    (smaller : left < right) (inside : right ≤ source.length) :
    (a.encode (source.take left)).length < (a.encode (source.take right)).length := by
  induction source generalizing left right with
  | nil => simp at inside; omega
  | cons head tail ih =>
    cases right with
    | zero => omega
    | succ n =>
      cases left with
      | zero =>
        obtain ⟨byte, rest, wordEq, _, _⟩ := a.markedWord head
        simp [encode, wordEq]
      | succ m =>
        have step := ih m n (by omega) (by simp only [List.length_cons] at inside; omega)
        simp only [List.take_succ_cons, encode, List.length_append]
        omega

/-- A nearest byte offset, in either direction, fixes a nearest symbol offset.
The match predicate describes bytes, not the behavior of any particular search library. -/
theorem nearest_encoded_match (source needle : List Symbol) (nonempty : needle ≠ [])
    (right : Bool) (offset : Nat)
    (hit : ∃ before after : List Byte,
      a.encode source = before ++ a.encode needle ++ after ∧ before.length = offset)
    (nearest : ∀ prior next : List Byte,
      a.encode source = prior ++ a.encode needle ++ next →
        ¬ (if right then offset < prior.length else prior.length < offset)) :
    ∃ before after : List Symbol, source = before ++ needle ++ after ∧
      (a.encode before).length = offset ∧
      ∀ prior next : List Symbol, source = prior ++ needle ++ next →
        ¬ (if right then before.length < prior.length else prior.length < before.length) := by
  obtain ⟨before, after, shape, lengthEq⟩ :=
    (a.encoded_match_needs_boundary source needle offset nonempty).mp hit
  refine ⟨before, after, shape, lengthEq, ?_⟩
  intro prior next other earlier
  have leftPrefix : source.take before.length = before := by simp [shape, List.append_assoc]
  have otherPrefix : source.take prior.length = prior := by simp [other, List.append_assoc]
  have matchOther : a.encode source = a.encode prior ++ a.encode needle ++ a.encode next := by
    simp [other, encode_append]
  apply nearest _ _ matchOther
  cases right
  · change prior.length < before.length at earlier
    change (a.encode prior).length < offset
    have bound : before.length ≤ source.length := by simp [shape]
    have result := a.encoded_offsets_strict source prior.length before.length earlier bound
    simpa only [otherPrefix, leftPrefix, lengthEq] using result
  · change before.length < prior.length at earlier
    change offset < (a.encode prior).length
    have bound : prior.length ≤ source.length := by simp [other]
    have result := a.encoded_offsets_strict source before.length prior.length earlier bound
    simpa only [leftPrefix, otherPrefix, lengthEq] using result

end Alphabet

end MoltPython.EncodedText
