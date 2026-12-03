import Lean.Data.Json

/-! Single-threaded observations from retained weak references. -/
set_option autoImplicit false

namespace MoltPython.Spec.WeakrefObservation
open Lean

private def tagged (tag : String) (value : Json) : Json :=
  .arr #[toJson tag, value]

private def error (kind : String) (identical : Bool) : Json :=
  .arr #[toJson "error", toJson kind, toJson identical]

private def clearance (name : String) : Json :=
  .arr #[toJson "clear", toJson name, toJson true]

private structure HashState where
  cached : Option Nat := none
  calls : Nat := 0

private def hash (state : HashState) (alive failFirst : Bool) :
    HashState × Json × List Json :=
  match state.cached with
  | some n => (state, tagged "return" (toJson n), [])
  | none =>
    if !alive then (state, error "TypeError" false, [])
    else
      let call := state.calls + 1
      let trace := [Json.arr #[toJson "hash", toJson "a", toJson call]]
      if failFirst && call == 1 then
        ({ state with calls := call }, error "ValueError" true, trace)
      else
        let n := if call == 1 then 41 else 73
        (⟨some n, call⟩, tagged "return" (toJson n), trace)

private theorem cached_hash_is_independent_of_referent
    (n calls : Nat) (alive failFirst : Bool) :
    hash ⟨some n, calls⟩ alive failFirst =
      (⟨some n, calls⟩, tagged "return" (toJson n), []) := rfl

private theorem first_error_is_not_cached :
    ((hash {} true true).1).cached = none := rfl

private def observation (row : List String) : Except String Json := do
  let [op, aliases, lifetime, first] := row
    | throw "expected four weak reference inputs"
  if !["hash", "eq", "ne", "eq-other"].contains op then throw "unknown weak reference operation"
  if !["same-ref", "same-target", "distinct-target"].contains aliases then throw "unknown alias relation"
  if !["live", "left-dead", "both-dead"].contains lifetime then throw "unknown lifetime"
  if !["none", "success", "raise"].contains first then throw "unknown hook result"
  let leftAlive := lifetime == "live"
  let distinct := aliases == "distinct-target"
  let same := aliases == "same-ref"
  let rightAlive := leftAlive || (distinct && lifetime == "left-dead")
  let clear := if leftAlive then [] else if same then [clearance "left"]
    else if !distinct then [clearance "right", clearance "left"]
    else if rightAlive then [clearance "left"] else [clearance "left", clearance "right"]
  let failFirst := first == "raise"
  let build := fun (prepared : Json) (values trace : List Json) =>
    Json.arr #[toJson [leftAlive, rightAlive], prepared, toJson values, toJson trace]
  if op == "hash" then
    let (state, pre, before) :=
      if first == "none" then ({}, Json.null, []) else hash {} true failFirst
    let (afterFirst, one, traceOne) := hash state leftAlive failFirst
    let (_, two, traceTwo) := hash afterFirst leftAlive failFirst
    return build pre [one, two] (before ++ clear ++ traceOne ++ traceTwo)
  if op == "eq-other" then
    return build Json.null [toJson ["NotImplemented"]] clear
  if leftAlive && rightAlive then
    let value := if failFirst then error "ValueError" true else toJson ["same-payload"]
    return build Json.null [value] (clear ++ [toJson [op, "a", if distinct then "b" else "a"]])
  let equal := if op == "eq" then same else !same
  return build Json.null [tagged "return" (toJson equal)] clear

def outputs (inputs : List (List String)) : Except String (List Json) :=
  inputs.mapM observation

private def proxyAnswer (trace : List Json) (outcome : Json) : Json :=
  .arr #[toJson trace, outcome]

private def proxyError (name : String) : Json :=
  proxyAnswer [] (tagged "error" (toJson name))

private def proxyHash (_callable _alive : Bool) : Json := proxyError "TypeError"

private theorem proxy_hash_precedes_referent_effects (callable alive : Bool) :
    proxyHash callable alive = proxyAnswer [] (tagged "error" (toJson "TypeError")) := rfl

private def proxyAttribute (alive invoke : Bool) (value : Nat) : Json :=
  if !alive then proxyError "ReferenceError"
  else if invoke then
    proxyAnswer [toJson ["bump"]] (tagged "return" (toJson (value + 1)))
  else proxyAnswer [] (tagged "return" (toJson value))

private theorem dead_proxy_attribute_precedes_referent_effects (invoke : Bool) (value : Nat) :
    proxyAttribute false invoke value = proxyError "ReferenceError" := rfl

private def proxyProbe (row : List String) : Except String Json := do
  let [dispatch, operation, lifetime] := row
    | throw "expected three weak proxy inputs"
  if dispatch == "attribute" then
    if !["read", "invoke"].contains operation then throw "unknown weak proxy attribute operation"
    if !["live", "proxy-dead"].contains lifetime then throw "unknown weak proxy lifetime"
    return proxyAttribute (lifetime == "live") (operation == "invoke") 1
  if operation == "hash" then
    if !["proxy", "callable-proxy"].contains dispatch then throw "unknown weak proxy kind"
    if !["live", "proxy-dead"].contains lifetime then throw "unknown weak proxy lifetime"
    return proxyHash (dispatch == "callable-proxy") (lifetime == "live")
  if !["ref-direct", "ref-left", "proxy-left"].contains dispatch then
    throw "unknown weak proxy comparison route"
  if !["eq", "ne", "lt"].contains operation then throw "unknown weak proxy comparison"
  if !["live", "ref-dead", "proxy-dead", "both-dead"].contains lifetime then
    throw "unknown weak reference and proxy lifetime"
  let proxyAlive := lifetime == "live" || lifetime == "ref-dead"
  let payload := toJson ["same-payload"]
  if dispatch == "proxy-left" then
    if !proxyAlive then return proxyError "ReferenceError"
    return proxyAnswer [toJson [operation, "proxy", "ReferenceType"]] payload
  if operation == "lt" then
    if dispatch == "ref-direct" then return proxyAnswer [] (toJson ["NotImplemented"])
    return proxyError (if proxyAlive then "TypeError" else "ReferenceError")
  if lifetime == "live" then
    return proxyAnswer [toJson [operation, "ref", "Target"]] payload
  return proxyAnswer [] (tagged "return" (toJson (operation == "ne")))

def proxyOutputs (inputs : List (List String)) : Except String (List Json) :=
  inputs.mapM proxyProbe

end MoltPython.Spec.WeakrefObservation
