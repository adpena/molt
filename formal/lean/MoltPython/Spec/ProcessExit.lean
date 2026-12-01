import Lean.Data.Json

/-! A projection of process shutdown onto visible output obligations.
This models successful callbacks and cleanup, not GC discovery or an
ordering among unrelated finalizers. -/
set_option autoImplicit false

namespace MoltPython.Spec

inductive ShutdownEffect where
  | finalizer (line : String)
  | suspendedGenerator (line : String)
  | bufferedTail (line : String)
  deriving Lean.FromJson

def ShutdownEffect.output : ShutdownEffect → String
  | .finalizer line | .suspendedGenerator line | .bufferedTail line => line

structure ShutdownState where
  lines : List String
  pending : List ShutdownEffect
  deriving Lean.FromJson

structure ExitCallback where
  line : String
  creates : List ShutdownEffect
  deriving Lean.FromJson

def runExitCallbacks (state : ShutdownState) (callbacks : List ExitCallback) : ShutdownState :=
  callbacks.reverse.foldl (fun current callback =>
    { lines := current.lines ++ [callback.line], pending := current.pending ++ callback.creates }) state

def drainOutput (state : ShutdownState) : List String :=
  state.lines ++ state.pending.map ShutdownEffect.output

theorem skip_drain_iff_no_pending (state : ShutdownState) :
    drainOutput state = state.lines ↔ state.pending = [] := by
  constructor
  · intro equal
    have size := congrArg List.length equal
    simp [drainOutput] at size
    exact size
  · intro empty
    simp [drainOutput, empty]

def normalShutdown (state : ShutdownState) (callbacks : List ExitCallback) : List String :=
  drainOutput (runExitCallbacks state callbacks)

theorem late_callback_invalidates_empty_obligation (initial : List String) (callbackLine tail : String) :
    normalShutdown ⟨initial, []⟩ [⟨callbackLine, [.finalizer tail]⟩] ≠ initial ++ [callbackLine] := by
  change drainOutput ⟨initial ++ [callbackLine], [.finalizer tail]⟩ ≠ _
  intro equal
  have bad := (skip_drain_iff_no_pending ⟨initial ++ [callbackLine], [.finalizer tail]⟩).mp equal
  cases bad

open Lean

def processExitOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let state ← row.getObjValAs? ShutdownState "state"
    let callbacks ← row.getObjValAs? (List ExitCallback) "callbacks"
    let mode ← row.getObjValAs? String "mode"
    let status ← row.getObjValAs? Nat "status"
    let lines ← match mode with
      | "normal" => pure (normalShutdown state callbacks)
      | "immediate" => pure state.lines
      | _ => throw "unsupported process exit mode"
    return Json.mkObj [("stdout", toJson lines), ("stderr", toJson ([] : List String)),
                       ("status", toJson status)]

end MoltPython.Spec
