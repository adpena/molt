import Lean.Data.Json

open Lean

namespace MoltPython.Spec.FloatNextAfter

def signBit : Nat := 0x8000000000000000
def infMagnitude : Nat := 0x7ff0000000000000
def maxWord : Nat := 0xffffffffffffffff
def magnitude (w : Nat) : Nat := w % signBit
def negative (w : Nat) : Bool := decide (signBit ≤ w)
def encode (neg : Bool) (m : Nat) : Nat := if neg then signBit + m else m

/-- Distance to the destination, identifying the two zero encodings as one position. -/
def distance (same : Bool) (a b : Nat) : Nat :=
  if same then max a b - min a b else a + b

/-- Relation of sign to a non-NaN intermediate. The starting sign owns exact zero. -/
def advance (same : Bool) (a b k : Nat) : Bool × Nat :=
  if same then (true, if b ≤ a then a - k else a + k)
  else if k ≤ a then (true, a - k)
  else (false, k - a)

/-- Raw IEEE binary64 result for Python's explicit nonnegative step count. -/
def bits (x y k : Nat) : Nat :=
  let a := magnitude x
  let b := magnitude y
  if k = 0 || infMagnitude < a then x
  else if infMagnitude < b then y
  else
    let same := negative x == negative y
    if distance same a b ≤ k then y
    else
      let (src, m) := advance same a b k
      encode (if src then negative x else negative y) m

theorem exact_landing (x y k : Nat) (positive : 0 < k)
    (xNonNaN : magnitude x ≤ infMagnitude) (yNonNaN : magnitude y ≤ infMagnitude)
    (arrived : distance (negative x == negative y) (magnitude x) (magnitude y) ≤ k) :
    bits x y k = y := by
  have hk : ¬ k = 0 := by omega
  have hx : ¬ infMagnitude < magnitude x := by omega
  have hy : ¬ infMagnitude < magnitude y := by omega
  simp [bits, hk, hx, hy, arrived]

theorem start_sign_at_zero (x y : Nat)
    (positive : 0 < magnitude x) (otherNonZero : 0 < magnitude y)
    (xNonNaN : magnitude x ≤ infMagnitude) (yNonNaN : magnitude y ≤ infMagnitude)
    (opposite : (negative x == negative y) = false) :
    bits x y (magnitude x) = encode (negative x) 0 := by
  have hk : ¬ magnitude x = 0 := by omega
  have hx : ¬ infMagnitude < magnitude x := by omega
  have hy : ¬ infMagnitude < magnitude y := by omega
  have hspan : ¬ magnitude x + magnitude y ≤ magnitude x := by omega
  simp [bits, hk, hx, hy, opposite, distance, hspan, advance]

theorem remaining_distance (same : Bool) (a b k : Nat) (interior : k < distance same a b) :
    let (sourceSide, m) := advance same a b k
    distance (sourceSide == same) m b = distance same a b - k := by
  cases same
  · change k < a + b at interior
    by_cases h : k ≤ a
    · simp only [advance, Bool.false_eq_true, ↓reduceIte, h, Bool.true_beq, distance]
      omega
    · have hm : k - a ≤ b := by omega
      simp only [advance, Bool.false_eq_true, ↓reduceIte, h, Bool.false_beq, Bool.not_false,
        distance, Nat.max_eq_right hm, Nat.min_eq_left hm]
      omega
  · by_cases h : b ≤ a
    · have hi : k < a - b := by simpa [distance, Nat.max_eq_left h, Nat.min_eq_right h] using interior
      have hm : b ≤ a - k := by omega
      simp only [advance, ↓reduceIte, h, Bool.true_beq, distance,
        Nat.max_eq_left h, Nat.min_eq_right h, Nat.max_eq_left hm, Nat.min_eq_right hm]
      omega
    · have hb : a ≤ b := by omega
      have hi : k < b - a := by simpa [distance, Nat.max_eq_right hb, Nat.min_eq_left hb] using interior
      have hm : a + k ≤ b := by omega
      simp only [advance, ↓reduceIte, h, Bool.true_beq, distance,
        Nat.max_eq_right hb, Nat.min_eq_left hb, Nat.max_eq_right hm, Nat.min_eq_left hm]
      omega

theorem nan_first (x y k : Nat) (xNaN : infMagnitude < magnitude x) :
    bits x y k = x := by simp [bits, xNaN]

theorem zero_steps_unchanged (x y : Nat) : bits x y 0 = x := by simp [bits]


private def observe (row : Json) : Except String Json := do
  let x ← row.getObjValAs? Nat "x_bits"
  let y ← row.getObjValAs? Nat "y_bits"
  let steps ← row.getObjValAs? Nat "steps"
  if x > maxWord || y > maxWord then throw "binary64 bits out of bounds"
  pure (toJson (bits x y steps))

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FloatNextAfter
