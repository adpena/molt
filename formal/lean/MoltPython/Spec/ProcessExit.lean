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

/-- Top-level, uncaught SystemExit payloads in the bounded subprocess model. -/
inductive ExitRequest where
  | noValue
  | code (status : Nat)
  | message (text : String)
  deriving Lean.FromJson

def ExitRequest.status : ExitRequest → Nat
  | .noValue => 0
  | .code status => status
  | .message _ => 1

def ExitRequest.diagnostic : ExitRequest → List String
  | .message text => [text]
  | _ => []

/-- An exit callback error is unraisable; unsuccessful standard stream
flushing instead changes the result delivered to the parent process. -/
structure ExitCleanup where
  callbackFails : Bool
  stdoutFlushFails : Bool
  stderrFlushFails : Bool
  deriving Lean.FromJson

def ExitCleanup.status (cleanup : ExitCleanup) (requested : Nat) : Nat :=
  if cleanup.stdoutFlushFails || cleanup.stderrFlushFails then 120 else requested

theorem cleanup_overrides_status_iff (cleanup : ExitCleanup) (requested : Nat)
    (different : requested ≠ 120) :
    cleanup.status requested ≠ requested ↔
      cleanup.stdoutFlushFails = true ∨ cleanup.stderrFlushFails = true := by
  cases cleanup with
  | mk callback stdout stderr =>
    cases stdout <;> cases stderr <;> simp [ExitCleanup.status, Ne.symm different]

theorem callback_failure_alone_keeps_status (failed : Bool) (requested : Nat) :
    ExitCleanup.status ⟨failed, false, false⟩ requested = requested := rfl

open Lean

/-- The labels here are the output of the checker's explicit unraisablehook,
not a specification of CPython's default traceback rendering. -/
def exitResultOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let request ← row.getObjValAs? ExitRequest "request"
    if request.status > 255 then throw "exit status outside the bounded subprocess model"
    if let .message value := request then
      unless value.toList.all (fun c => c >= ' ' && c <= '~') do
        throw "message must be one printable ASCII line"
    let cleanup ← row.getObjValAs? ExitCleanup "cleanup"
    let stdout := if cleanup.callbackFails then ["next callback"] else []
    let stderr := request.diagnostic ++
      (if cleanup.callbackFails then ["unraisable OSError: callback"] else []) ++
      (if cleanup.stdoutFlushFails then ["unraisable OSError: stdout"] else [])
    return Json.mkObj [("stdout", toJson stdout), ("stderr", toJson stderr),
                       ("status", toJson (cleanup.status request.status))]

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
