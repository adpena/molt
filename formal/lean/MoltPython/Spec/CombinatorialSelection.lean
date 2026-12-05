import Lean.Data.Json

namespace MoltPython.Spec.CombinatorialSelection

/-- Product of the first k descending factors, with an empty product of one. -/
def falling (n : Nat) : Nat → Nat
  | 0 => 1
  | k + 1 => n * falling (n - 1) k

def comb (n k : Nat) : Nat :=
  if k > n then 0 else falling n k / falling k k

def perm (n k : Nat) : Nat :=
  if k > n then 0 else falling n k

theorem falling_split (n a b : Nat) :
    falling n (a + b) = falling n a * falling (n - a) b := by
  induction a generalizing n with
  | zero => simp [falling]
  | succ a ih =>
    rw [Nat.succ_add, falling, ih (n - 1), falling, Nat.mul_assoc]
    have h : n - (a + 1) = n - 1 - a := by omega
    rw [h]

theorem falling_pos {n k : Nat} (h : k ≤ n) : 0 < falling n k := by
  induction k generalizing n with
  | zero => simp [falling]
  | succ k ih =>
    rw [falling]
    exact Nat.mul_pos (by omega) (ih (by omega))

/-- An ordered selection followed by its remaining ordering is a full ordering. -/
theorem perm_factorial_decomposition {n k : Nat} (h : k ≤ n) :
    perm n k * falling (n - k) (n - k) = falling n n := by
  simp only [perm, ite_eq_right (Nat.not_lt.mpr h), ← falling_split, Nat.add_sub_of_le h]

inductive Query where
  | comb (n k : Int)
  | perm (n : Int) (k : Option Int)
  deriving Repr, DecidableEq

inductive Result where
  | value (n : Nat)
  | negativeN
  | negativeK
  | negativeFactorial
  deriving Repr, DecidableEq

private def evalPair (op : Nat → Nat → Nat) (n k : Int) : Result :=
  if n < 0 then .negativeN else if k < 0 then .negativeK
  else .value (op n.toNat k.toNat)

def eval : Query → Result
  | .comb n k => evalPair comb n k
  | .perm n (some k) => evalPair perm n k
  | .perm n none => if n < 0 then .negativeFactorial else .value (falling n.toNat n.toNat)

theorem both_negative (n k : Int) (hn : n < 0) :
    eval (.comb n k) = .negativeN ∧ eval (.perm n (some k)) = .negativeN := by
  simp [eval, evalPair, hn]

theorem perm_none_eq_diagonal (n : Int) (h : ¬ n < 0) :
    eval (.perm n none) = eval (.perm n (some n)) := by
  simp [eval, evalPair, perm, h]

/-- This replay covers a declared finite input subset, not general index conversion:
    signed square [-4, 40]², None on the same interval, and two full high rows. -/
def supported (n : Int) (k : Option Int) : Bool :=
  decide ((-4 ≤ n ∧ n ≤ 40) ∨ n = 67 ∨ n = 100) &&
    (match k with
    | none => true
    | some k => decide (-4 ≤ k ∧ k ≤ (if n ≤ 40 then 40 else n + 1)))

theorem comb_diagonal (n : Nat) : comb n n = 1 := by
  simp [comb, Nat.div_self (falling_pos (Nat.le_refl n))]

open Lean (Json)

private def bound (n : Int) (k : Option Int) (query : Query) : Except String Query :=
  if supported n k then pure query else .error "selection outside replay domain"

def decode (input : Json) : Except String Query := do
  let xs ← input.getArr?
  if xs.size != 3 then throw "expected [operation, n, k]"
  let op ← xs[0]!.getStr?
  let n ← xs[1]!.getInt?
  match op, xs[2]! with
  | "comb", k =>
    let k ← k.getInt?
    bound n (some k) (.comb n k)
  | "perm", .null => bound n none (.perm n none)
  | "perm", k =>
    let k ← k.getInt?
    bound n (some k) (.perm n (some k))
  | _, _ => throw "unknown selection operation"

private def valueError (message : String) : Json :=
  Json.mkObj [("raise", .str "ValueError"), ("message", .str message)]

def encode (r : Result) : Json :=
  match r with
  | .value n => Json.mkObj [("return", Lean.toJson n)]
  | .negativeN => valueError "n must be a non-negative integer"
  | .negativeK => valueError "k must be a non-negative integer"
  | .negativeFactorial => valueError "factorial() not defined for negative values"

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun input => (encode ∘ eval) <$> decode input

end MoltPython.Spec.CombinatorialSelection
