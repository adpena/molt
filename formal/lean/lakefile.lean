import Lake
open Lake DSL

package MoltTIR where
  leanOptions := #[
    ⟨`autoImplicit, false⟩
  ]

@[default_target]
lean_lib MoltTIR where
  srcDir := "."
  roots := #[`MoltTIR.Basic, `MoltTIR.Types, `MoltTIR.Syntax, `MoltTIR.WellFormed,
             `MoltTIR.Semantics.State, `MoltTIR.Semantics.EvalExpr,
             `MoltTIR.Semantics.ExecBlock, `MoltTIR.Semantics.ExecFunc,
             `MoltTIR.Semantics.Determinism,
             `MoltTIR.Semantics.BlockCorrect, `MoltTIR.Semantics.FuncCorrect,
             `MoltTIR.CFG, `MoltTIR.CFG.Loops,
             `MoltTIR.Passes.Effects,
             `MoltTIR.Passes.ConstFold, `MoltTIR.Passes.ConstFoldCorrect,
             `MoltTIR.Passes.DCE, `MoltTIR.Passes.DCECorrect,
             `MoltTIR.Passes.Lattice, `MoltTIR.Passes.SCCP, `MoltTIR.Passes.SCCPCorrect,
             `MoltTIR.Passes.SCCPMulti, `MoltTIR.Passes.SCCPMultiCorrect,
             `MoltTIR.Passes.LICM, `MoltTIR.Passes.LICMCorrect,
             `MoltTIR.Passes.CSE, `MoltTIR.Passes.CSECorrect,
             `MoltTIR.Passes.GuardHoist, `MoltTIR.Passes.GuardHoistCorrect,
             `MoltTIR.Passes.JoinCanon, `MoltTIR.Passes.JoinCanonCorrect,
             `MoltTIR.Passes.EdgeThread, `MoltTIR.Passes.EdgeThreadCorrect,
             `MoltTIR.Passes.Pipeline, `MoltTIR.Passes.FullPipeline,
             `MoltTIR.SSA.Dominance,
             `MoltTIR.SSA.WellFormedSSA,
             `MoltTIR.SSA.CSEHelpers,
             `MoltTIR.SSA.PassPreservesSSA,
             `MoltTIR.SSA.Properties,
             `MoltTIR.AbstractInterp.Lattice,
             `MoltTIR.AbstractInterp.GaloisConnection,
             `MoltTIR.AbstractInterp.AbsValue,
             `MoltTIR.AbstractInterp.Widening,
             `MoltTIR.Runtime.NanBox, `MoltTIR.Runtime.NanBoxCorrect,
             `MoltTIR.Runtime.Refcount,
             `MoltTIR.Optimization.RefcountElision,
             `MoltTIR.Runtime.RCElisionCorrect,
             `MoltTIR.Runtime.WasmNative,
             `MoltTIR.Runtime.WasmABI, `MoltTIR.Runtime.WasmNativeCorrect,
             `MoltTIR.Determinism.CompileDeterminism,
             `MoltTIR.Determinism.CrossPlatform,
             `MoltTIR.Determinism.BuildReproducibility,
             `MoltTIR.Meta.SorryAudit,
             `MoltTIR.Meta.Completeness,
             `MoltTIR.Simulation.Diagram,
             `MoltTIR.Simulation.PassSimulation,
             `MoltTIR.Simulation.Compose,
             `MoltTIR.Simulation.Adequacy,
             `MoltTIR.Simulation.FullChain,
             `MoltTIR.Compilation.ForwardSimulation,
             `MoltTIR.Compilation.CompilationCorrectness,
             `MoltTIR.Validation.TranslationValidation,
             `MoltTIR.Validation.ConstFoldValid,
             `MoltTIR.Validation.SCCPValid,
             `MoltTIR.Validation.DCEValid,
             `MoltTIR.EndToEndProperties,
             `MoltTIR.EndToEnd,
             `MoltTIR.Backend.WasmSyntax,
             `MoltTIR.Passes.BCE, `MoltTIR.Passes.StrengthReduction, `MoltTIR.Passes.Unboxing,
             `MoltTIR.Runtime.CapabilityGate, `MoltTIR.Runtime.IntrinsicContracts,
             `MoltTIR.Semantics.ExceptionModel,
             `MoltTIR.Passes.BCECorrect, `MoltTIR.Passes.TypeRefine,
             `MoltTIR.Termination.PassTermination,
             `MoltTIR.Tests.Smoke]

@[default_target]
lean_lib MoltPython where
  srcDir := "."
  roots := #[`MoltPython.Syntax, `MoltPython.Values, `MoltPython.Env,
             `MoltPython.Semantics.EvalExpr, `MoltPython.Semantics.Determinism,
             `MoltPython.Semantics.FuelMono,
             `MoltPython.Properties.TypeSafety, `MoltPython.Spec.IntDivMod, `MoltPython.Spec.ExpressionProtocol, `MoltPython.Spec.RangeProtocol,
             `MoltPython.Spec.CallableIterator, `MoltPython.Spec.AsyncIterationBoundary, `MoltPython.Spec.NextProtocol, `MoltPython.Spec.SequenceRepeatAdmission, `MoltPython.Spec.FilterProtocol, `MoltPython.Spec.IntConversion, `MoltPython.Spec.EnumerateProtocol, `MoltPython.Spec.ReverseSequence, `MoltPython.Spec.ForwardSequence, `MoltPython.Spec.IteratorStateAdmission, `MoltPython.Spec.FormattedField, `MoltPython.Spec.FormatDispatch, `MoltPython.Spec.SumLifecycle, `MoltPython.Spec.SumCompensated, `MoltPython.Spec.RoundDispatch, `MoltPython.Spec.HashDispatch, `MoltPython.Spec.TupleHashCustody, `MoltPython.Spec.StringJoin, `MoltPython.Spec.StringTranslate, `MoltPython.Spec.StringPartition, `MoltPython.Spec.AlignedTextSearch, `MoltPython.Spec.SurrogatePassWords, `MoltPython.Spec.CharacterProtocol, `MoltPython.Spec.ListSearchCustody, `MoltPython.Spec.DictFromKeys, `MoltPython.Spec.DictUpdate, `MoltPython.Spec.SetDisjointness, `MoltPython.Spec.SetResultCustody,
             `MoltPython.Spec.StatementExit, `MoltPython.Spec.ControlProtocol,
             `MoltPython.Spec.ListStore, `MoltPython.Spec.ListProtocol,
             `MoltPython.Spec.CellStore, `MoltPython.Spec.CellProtocol,
             `MoltPython.Spec.CallBinding, `MoltPython.Spec.KeywordExpansion,
             `MoltPython.Spec.PositionalExpansion, `MoltPython.Spec.MixedExpansion,
             `MoltPython.Spec.ProcessExit, `MoltPython.Spec.Comprehension,
             `MoltPython.Spec.GeneratorProtocol,
             `MoltPython.Spec.Delegation,
             `MoltPython.Spec.AsyncGenerator,
             `MoltPython.Spec.ExceptionGroup,
             `MoltPython.Spec.ExceptionNotes,
             `MoltPython.Spec.ExceptionState,
             `MoltPython.Spec.ContextProtocol,
             `MoltPython.Spec.TaskCancellation,
             `MoltPython.Spec.ContextToken,
             `MoltPython.Spec.ContextRun,
             `MoltPython.Spec.DescriptorRead,
             `MoltPython.Spec.ClassHooks,
             `MoltPython.Spec.ClassBases,
             `MoltPython.Spec.ClassCell,
             `MoltPython.Spec.NumericDispatch, `MoltPython.Spec.MathRemainder, `MoltPython.Spec.ModularPower,
             `MoltPython.Spec.BinaryExpandTabs,
             `MoltPython.Spec.BytearrayExtend,
             `MoltPython.Spec.CombinatorialSelection,
             `MoltPython.Spec.FloatFrexp,
             `MoltPython.Spec.FloatIntCompare,
             `MoltPython.Spec.GcdLcm,
             `MoltPython.Spec.IntBitMeasures,
             `MoltPython.Spec.IntByteConversion,
             `MoltPython.Spec.IntegerSqrt,
             `MoltPython.Spec.Lockstep,
             `MoltPython.Spec.SetPop,
             `MoltPython.Spec.TruthFold,
             `MoltPython.Spec.ZipProtocol,
             `MoltPython.Spec.ClassAnnotations,
             `MoltPython.Spec.DeepcopyEntry,
             `MoltPython.Spec.DeepcopyCompletion,
             `MoltPython.Spec.BisectProtocol,
             `MoltPython.Spec.MappingMatch,
             `MoltPython.Spec.SequenceMatch,
             `MoltPython.Spec.WeakrefObservation,
             `MoltPython.Spec.BytesPercent, `MoltPython.Spec.BytesHexProtocol, `MoltPython.Spec.BytesFromHex,
             `MoltPython.Spec.BinaryAffix,
             `MoltPython.Spec.ImportFromMetadata,
             `MoltPython.Spec.ImportAdmission,
             `MoltPython.Spec.FrameHomeReceipt,
             `MoltPython.Spec.DictKeyIdentity,
             `MoltPython.Spec.BufferCustody,
             `MoltPython.Spec.PathProtocol,
             `MoltPython.Spec.SliceGeometry,
             `MoltPython.Spec.BufferGeometry,
             `MoltPython.Spec.FieldReceipt,
             `MoltPython.Discovery.Reachability, `MoltPython.Discovery.Receipt]

@[default_target]
lean_lib MoltLowering where
  srcDir := "."
  roots := #[`MoltLowering.ASTtoTIR, `MoltLowering.Properties,
             `MoltLowering.EnvCorr,
             `MoltLowering.LowerExprInv,
             `MoltLowering.Correct, `MoltLowering.IntDivMod]

lean_exe discovery_receipt where
  root := `MoltPython.Discovery.ReceiptMain

lean_exe python_spec where
  root := `MoltPython.Spec.Main
