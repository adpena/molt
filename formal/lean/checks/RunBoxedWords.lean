/- Run from formal/lean after building the project's model library. -/
import Init.System.IO

open System

private def checked (process : IO.Process.SpawnArgs) : IO String := do
  let result ← IO.Process.output process
  unless result.exitCode == 0 do
    throw <| IO.userError s!"{process.cmd} exited {result.exitCode}\n{result.stdout}{result.stderr}"
  return result.stdout

def main (args : List String) : IO Unit := do
  let lean ← IO.appPath
  match args with
  | [] => IO.FS.withTempDir fun dir => do
    -- rustc and Lean ship different LLVM libraries on macOS. Run Cargo in
    -- its original environment, then verify in Lake's project environment.
    -- A shared Cargo target can contain a different checkout with older source
    -- timestamps. Build this dependency-free emitter against the current tree.
    let target := dir / "cargo"
    discard <| checked {
      cmd := (← IO.getEnv "CARGO").getD "cargo"
      env := #[("CARGO_BUILD_BUILD_DIR", some (dir / "build").toString)]
      args := #["build", "--quiet", "--locked", "--target-dir", target.toString,
        "-p", "molt-codegen-abi", "--example", "boxed_word_terms"] }
    -- Execute this image directly. Cargo's configured target runner must not
    -- supply proof terms or report success on the emitter's behalf.
    let emitter := target / "debug" / "examples" / "boxed_word_terms"
    let source ← checked { cmd := emitter.toString }
    IO.FS.writeFile (dir / "GeneratedBoxedWords.lean") source
    let some bin := lean.parent | throw <| IO.userError "Lean toolchain has no bin directory"
    discard <| checked {
      cmd := (bin / "lake").toString
      env := #[("LEAN", some lean.toString), ("LEAN_PATH", none), ("LEAN_SYSROOT", none)]
      args := #["env", lean.toString, "--run", "checks/RunBoxedWords.lean", dir.toString] }
  | [directory] =>
    let dir : FilePath := directory
    let projectPath := SearchPath.parse ((← IO.getEnv "LEAN_PATH").getD "")
    let verify := fun (args : Array String) => checked {
      cmd := lean.toString
      env := #[("LEAN_PATH", some (SearchPath.toString (dir :: projectPath)))]
      args := #["-DwarningAsError=true"] ++ args }
    discard <| verify #[s!"--root={dir}", "-o", (dir / "GeneratedBoxedWords.olean").toString,
      (dir / "GeneratedBoxedWords.lean").toString]
    discard <| verify #["--root=checks", "-o", (dir / "BoxedWords.olean").toString,
      "checks/BoxedWords.lean"]
    discard <| verify #["checks/RequireBoxedWords.lean"]
  | _ => throw <| IO.userError "expected the formal check's temporary directory"
