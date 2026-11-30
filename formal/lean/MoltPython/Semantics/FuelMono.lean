/-
  Fuel monotonicity for evalPyExpr — mutual induction with evalExprList,
  evalCompareChain, and evalBoolOp.
-/
import MoltPython.Semantics.EvalExpr

set_option maxHeartbeats 6400000
set_option autoImplicit false

namespace MoltPython

private theorem compareChainFrom_fuel_mono
    (a b : PyExpr → Option PyValue)
    (hEval : ∀ e v, a e = some v → b e = some v)
    (f : Nat) (lv : PyValue) (ops : List CompareOp) (es : List PyExpr) (r : Bool)
    (h : compareChainFromM a f lv ops es = some r)
    (g : Nat) (hle : f ≤ g) :
    compareChainFromM b g lv ops es = some r := by
  induction f generalizing g lv ops es with
  | zero =>
    cases g <;> cases ops <;> cases es <;> simp_all [compareChainFromM, richCompareFromM]
  | succ f ih =>
    obtain ⟨g, rfl⟩ : ∃ n, g = n + 1 := ⟨g - 1, by omega⟩
    cases ops with
    | nil => simpa [compareChainFromM, richCompareFromM, builtinComparisonM] using h
    | cons op ops =>
      cases es with
      | nil => simpa [compareChainFromM, richCompareFromM, builtinComparisonM] using h
      | cons e es =>
        cases hRight : a e with
        | none => simp [compareChainFromM, richCompareFromM, builtinComparisonM, hRight] at h
        | some rv =>
          have hRight' := hEval e rv hRight
          cases hc : evalCompareOp op lv rv with
          | none =>
            by_cases ht : (ops.isEmpty || es.isEmpty) = true <;>
              simp [compareChainFromM, richCompareFromM, builtinComparisonM, hRight, hc, ht, failure] at h
          | some x =>
            cases x
            · simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight', hc] using
                (show some false = some r by simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight, hc] using h)
            · by_cases ht : (ops.isEmpty || es.isEmpty) = true
              · simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight', hc, ht] using
                  (show some true = some r by
                    simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight, hc, ht] using h)
              · simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight', hc, ht] using
                  ih rv ops es (by
                    simpa [compareChainFromM, richCompareFromM, builtinComparisonM, hRight, hc, ht] using h)
                    g (by omega)

private theorem compareChain_fuel_mono
    (a b : PyExpr → Option PyValue)
    (hEval : ∀ e v, a e = some v → b e = some v)
    (f g : Nat) (hle : f ≤ g) (left : PyExpr) (ops : List CompareOp)
    (es : List PyExpr) (r : Bool)
    (h : compareChainM a f left ops es = some r) :
    compareChainM b g left ops es = some r := by
  cases f with
  | zero => cases g <;> cases ops <;> cases es <;> simp_all [compareChainM, richCompareM]
  | succ f =>
    obtain ⟨g, rfl⟩ : ∃ n, g = n + 1 := ⟨g - 1, by omega⟩
    cases ops with
    | nil => simpa [compareChainM, richCompareM] using h
    | cons op ops =>
      cases es with
      | nil => simpa [compareChainM, richCompareM] using h
      | cons e es =>
        cases hl : a left with
        | none => simp [compareChainM, richCompareM, hl] at h
        | some lv =>
          have hl' := hEval left lv hl
          simp only [compareChainM, richCompareM, hl] at h
          simpa [compareChainM, richCompareM, compareChainFromM, hl'] using
            compareChainFrom_fuel_mono a b hEval (f + 1) lv (op :: ops) (e :: es) r (by simpa [compareChainFromM] using h) (g + 1) hle

private theorem boolChain_fuel_mono
    (a b : PyExpr → Option PyValue)
    (hEval : ∀ e v, a e = some v → b e = some v)
    (c : Bool) (z v : PyValue) (f : Nat) (es : List PyExpr)
    (h : boolChainM a (some ∘ PyValue.truthy) c z f es = some v)
    (g : Nat) (hle : f ≤ g) :
    boolChainM b (some ∘ PyValue.truthy) c z g es = some v := by
  induction f generalizing g es with
  | zero =>
    cases es with
    | nil => cases g <;> simp_all [boolChainM, boolSelectM]
    | cons => simp [boolChainM, boolSelectM] at h
  | succ f ih =>
    obtain ⟨g, rfl⟩ : ∃ n, g = n + 1 := ⟨g - 1, by omega⟩
    cases es with
    | nil => simpa [boolChainM, boolSelectM] using h
    | cons e rest =>
      cases rest with
      | nil => exact hEval e v (by simpa [boolChainM, boolSelectM] using h)
      | cons next tail =>
        cases he : a e with
        | none => simp [boolChainM, boolSelectM, he] at h
        | some ve =>
          have he' := hEval e ve he
          by_cases hc : ve.truthy = c
          · simpa [boolChainM, boolSelectM, he', hc] using
              ih (next :: tail) (by simpa [boolChainM, boolSelectM, he, hc] using h) g (by omega)
          · simpa [boolChainM, boolSelectM, he', hc] using
              (show some ve = some v by simpa [boolChainM, boolSelectM, he, hc] using h)

/-- Mutual fuel monotonicity: all four evaluation functions are monotone in fuel. -/
private theorem fuel_mono_quad (f : Nat) :
    (∀ (env : PyEnv) (e : PyExpr) (v : PyValue),
      evalPyExpr f env e = some v → ∀ f', f ≤ f' → evalPyExpr f' env e = some v) ∧
    (∀ (env : PyEnv) (es : List PyExpr) (vs : List PyValue),
      evalExprList f env es = some vs → ∀ f', f ≤ f' → evalExprList f' env es = some vs) ∧
    (∀ (env : PyEnv) (left : PyExpr) (ops : List CompareOp) (comps : List PyExpr) (v : PyValue),
      evalCompareChain f env left ops comps = some v → ∀ f', f ≤ f' →
      evalCompareChain f' env left ops comps = some v) ∧
    (∀ (env : PyEnv) (op : BoolOp) (vals : List PyExpr) (v : PyValue),
      evalBoolOp f env op vals = some v → ∀ f', f ≤ f' →
      evalBoolOp f' env op vals = some v) := by
  induction f with
  | zero =>
    refine ⟨?_, ?_, ?_, ?_⟩
    · intro env e v h; simp [evalPyExpr] at h
    · intro env es vs h f' hle
      cases es with
      | nil => cases f' <;> simp_all [evalExprList]
      | cons => simp [evalExprList] at h
    · intro env left ops comps v h f' hle
      cases ops with
      | nil => cases f' <;> simp_all [evalCompareChain, compareChainM, richCompareM]
      | cons op ops' =>
        cases comps with
        | nil => cases f' <;> simp_all [evalCompareChain, compareChainM, richCompareM]
        | cons => simp [evalCompareChain, compareChainM, richCompareM] at h
    · intro env op vals v h f' hle
      cases vals with
      | nil => cases op <;> cases f' <;> simp_all [evalBoolOp, boolChainM, boolSelectM]
      | cons => simp [evalBoolOp, boolChainM, boolSelectM] at h
  | succ m ih =>
    obtain ⟨ih_e, ih_l, ih_c, ih_b⟩ := ih
    refine ⟨?_, ?_, ?_, ?_⟩
    · -- evalPyExpr
      intro env e v heval f' hle
      obtain ⟨n, rfl⟩ : ∃ n, f' = n + 1 := ⟨f' - 1, by omega⟩
      have hmn : m ≤ n := by omega
      cases e with
      | intLit _ | floatLit _ | boolLit _ | strLit _ | noneLit =>
        simp [evalPyExpr] at heval ⊢; exact heval
      | name x => simp [evalPyExpr] at heval ⊢; exact heval
      | binOp op left right =>
        simp only [evalPyExpr] at heval ⊢
        match hl : evalPyExpr m env left, hr : evalPyExpr m env right with
        | some va, some vb =>
          rw [ih_e env left va hl n hmn, ih_e env right vb hr n hmn]
          simp [hl, hr] at heval; exact heval
        | some _, none => simp [hl, hr] at heval
        | none, _ => simp [hl] at heval
      | unaryOp op operand =>
        simp only [evalPyExpr] at heval ⊢
        match ho : evalPyExpr m env operand with
        | some va =>
          rw [ih_e env operand va ho n hmn]; simp [ho] at heval; exact heval
        | none => simp [ho] at heval
      | ifExpr test body orElse =>
        simp only [evalPyExpr] at heval ⊢
        match ht : evalPyExpr m env test with
        | some vt =>
          rw [ih_e env test vt ht n hmn]; simp [ht] at heval ⊢
          split <;> simp_all
          all_goals exact ih_e env _ v (by assumption) n hmn
        | none => simp [ht] at heval
      | call _ _ => simp [evalPyExpr] at heval
      | subscript value slice =>
        simp only [evalPyExpr] at heval ⊢
        match hv : evalPyExpr m env value, hs : evalPyExpr m env slice with
        | some vv, some sv =>
          rw [ih_e env value vv hv n hmn, ih_e env slice sv hs n hmn]
          simp [hv, hs] at heval; exact heval
        | some _, none => simp [hv, hs] at heval
        | none, _ => simp [hv] at heval
      | listExpr elts =>
        simp only [evalPyExpr] at heval ⊢
        match he : evalExprList m env elts with
        | some vs =>
          rw [ih_l env elts vs he n hmn]; simp [he] at heval; subst heval; rfl
        | none => simp [he] at heval
      | tupleExpr elts =>
        simp only [evalPyExpr] at heval ⊢
        match he : evalExprList m env elts with
        | some vs =>
          rw [ih_l env elts vs he n hmn]; simp [he] at heval; subst heval; rfl
        | none => simp [he] at heval
      | dictExpr keys values =>
        simp only [evalPyExpr] at heval ⊢
        match hk : evalExprList m env keys, hv : evalExprList m env values with
        | some ks, some vs =>
          rw [ih_l env keys ks hk n hmn, ih_l env values vs hv n hmn]
          simp [hk, hv] at heval; subst heval; rfl
        | some _, none => simp [hk, hv] at heval
        | none, _ => simp [hk] at heval
      | compare left ops comps =>
        simp only [evalPyExpr] at heval ⊢
        exact ih_c env left ops comps v heval n hmn
      | boolOp op vals =>
        simp only [evalPyExpr] at heval ⊢
        exact ih_b env op vals v heval n hmn
    · -- evalExprList
      intro env es vs heval f' hle
      obtain ⟨n, rfl⟩ : ∃ n, f' = n + 1 := ⟨f' - 1, by omega⟩
      have hmn : m ≤ n := by omega
      cases es with
      | nil => cases m <;> cases n <;> simp_all [evalExprList]
      | cons e rest =>
        simp only [evalExprList] at heval ⊢
        match he : evalPyExpr m env e, hr : evalExprList m env rest with
        | some v, some vrest =>
          rw [ih_e env e v he n hmn, ih_l env rest vrest hr n hmn]
          simp [he, hr] at heval; subst heval; rfl
        | some _, none => simp [he, hr] at heval
        | none, _ => simp [he] at heval
    · -- evalCompareChain
      intro env left ops comps v heval f' hle
      obtain ⟨n, rfl⟩ : ∃ n, f' = n + 1 := ⟨f' - 1, by omega⟩
      have hmn : m ≤ n := by omega
      simp only [evalCompareChain] at heval ⊢
      cases hc : compareChainM (evalPyExpr m env) (m + 1) left ops comps with
      | none => simp [hc] at heval
      | some result =>
        have he : ∀ e v, evalPyExpr m env e = some v → evalPyExpr n env e = some v :=
          fun e v h => ih_e env e v h n hmn
        rw [compareChain_fuel_mono _ _ he (m + 1) (n + 1) hle left ops comps result hc]
        simpa [hc] using heval
    · -- evalBoolOp
      intro env op vals v heval f' hle
      obtain ⟨n, rfl⟩ : ∃ n, f' = n + 1 := ⟨f' - 1, by omega⟩
      have hmn : m ≤ n := by omega
      simp only [evalBoolOp] at heval ⊢
      exact boolChain_fuel_mono _ _ (fun e x h => ih_e env e x h n hmn)
        _ _ v (m + 1) vals heval (n + 1) hle

/-- evalPyExpr is monotone in fuel. -/
theorem evalPyExpr_fuel_mono (f : Nat) (env : PyEnv) (e : PyExpr) (v : PyValue)
    (heval : evalPyExpr f env e = some v) (f' : Nat) (hle : f ≤ f') :
    evalPyExpr f' env e = some v :=
  (fuel_mono_quad f).1 env e v heval f' hle

end MoltPython
