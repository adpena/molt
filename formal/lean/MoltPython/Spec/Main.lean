import Lean.Data.Json
import MoltPython.Spec.HeapSelection
import MoltPython.Spec.HeapPushPopCustody
import MoltPython.Spec.HeapReplaceCustody
import MoltPython.Spec.FloatFrexp
import MoltPython.Spec.FloatSignClass
import MoltPython.Spec.ComplexCloseness
import MoltPython.Spec.AnnotationCachePublication
import MoltPython.Spec.ComplexLog
import MoltPython.Spec.ComplexRect
import MoltPython.Spec.ComplexRadius
import MoltPython.Spec.FloatUlp
import MoltPython.Spec.FloatNextAfter
import MoltPython.Spec.FloatFmod
import MoltPython.Spec.ModfBits
import MoltPython.Spec.MathRemainder
import MoltPython.Spec.FsumReduction
import MoltPython.Spec.CombinatorialSelection
import MoltPython.Spec.Factorial
import MoltPython.Spec.IntegerSqrt
import MoltPython.Spec.SetPop
import MoltPython.Spec.BinaryExpandTabs
import MoltPython.Spec.IntBitMeasures
import MoltPython.Spec.IntByteConversion
import MoltPython.Spec.GcdLcm
import MoltPython.Spec.FloatIntCompare
import MoltPython.Spec.ModularPower
import MoltPython.Spec.IntDivMod
import MoltPython.Spec.ExpressionProtocol
import MoltPython.Spec.RangeProtocol
import MoltPython.Spec.CallableIterator
import MoltPython.Spec.AsyncIterationBoundary
import MoltPython.Spec.NextProtocol
import MoltPython.Spec.TruthFold
import MoltPython.Spec.BytearrayExtend
import MoltPython.Spec.ZipProtocol
import MoltPython.Spec.SequenceRepeatAdmission
import MoltPython.Spec.FilterProtocol
import MoltPython.Spec.IntConversion
import MoltPython.Spec.EnumerateProtocol
import MoltPython.Spec.ReverseSequence
import MoltPython.Spec.ForwardSequence
import MoltPython.Spec.FormattedField
import MoltPython.Spec.FormatDispatch
import MoltPython.Spec.SumLifecycle
import MoltPython.Spec.ProductLifecycle
import MoltPython.Spec.SumProdLifecycle
import MoltPython.Spec.FMeanCustody
import MoltPython.Spec.DistCustody
import MoltPython.Spec.TupleFailureCustody
import MoltPython.Spec.SumCompensated
import MoltPython.Spec.RoundDispatch
import MoltPython.Spec.ExceptionState
import MoltPython.Spec.HashDispatch
import MoltPython.Spec.TupleHashCustody
import MoltPython.Spec.TupleIndex
import MoltPython.Spec.IsliceCustody
import MoltPython.Spec.PredicateIterator
import MoltPython.Spec.Compress
import MoltPython.Spec.Cycle
import MoltPython.Spec.GroupBy
import MoltPython.Spec.Batched
import MoltPython.Spec.Pairwise
import MoltPython.Spec.AccumulateCustody
import MoltPython.Spec.TeeFrontier
import MoltPython.Spec.StringJoin
import MoltPython.Spec.StringTranslate
import MoltPython.Spec.StringPartition
import MoltPython.Spec.SurrogatePassWords
import MoltPython.Spec.CharacterProtocol
import MoltPython.Spec.ListSearchCustody
import MoltPython.Spec.DictFromKeys
import MoltPython.Spec.DictUpdate
import MoltPython.Spec.HeapMergeDemand
import MoltPython.Spec.SetDisjointness
import MoltPython.Spec.SetResultCustody
import MoltPython.Spec.ControlProtocol
import MoltPython.Spec.ListProtocol
import MoltPython.Spec.CellProtocol
import MoltPython.Spec.CallBinding
import MoltPython.Spec.KeywordExpansion
import MoltPython.Spec.PositionalExpansion
import MoltPython.Spec.MixedExpansion
import MoltPython.Spec.ProcessExit
import MoltPython.Spec.Comprehension
import MoltPython.Spec.GeneratorProtocol
import MoltPython.Spec.Delegation
import MoltPython.Spec.AsyncGenerator
import MoltPython.Spec.ExceptionGroup
import MoltPython.Spec.ExceptionNotes
import MoltPython.Spec.ContextProtocol
import MoltPython.Spec.TaskCancellation
import MoltPython.Spec.ContextToken
import MoltPython.Spec.ContextRun
import MoltPython.Spec.DescriptorRead
import MoltPython.Spec.ClassHooks
import MoltPython.Spec.ClassBases
import MoltPython.Spec.ClassCell
import MoltPython.Spec.NumericDispatch
import MoltPython.Spec.ClassAnnotations
import MoltPython.Spec.DeepcopyEntry
import MoltPython.Spec.DeepcopyCompletion
import MoltPython.Spec.BisectProtocol
import MoltPython.Spec.MappingMatch
import MoltPython.Spec.SequenceMatch
import MoltPython.Spec.BytesPercent
import MoltPython.Spec.BytesHexProtocol
import MoltPython.Spec.BytesFromHex
import MoltPython.Spec.BinaryAffix
import MoltPython.Spec.BinaryPadding
import MoltPython.Spec.SplitLines
import MoltPython.Spec.ByteIdentity
import MoltPython.Spec.WeakrefObservation
import MoltPython.Spec.ImportFromMetadata
import MoltPython.Spec.ImportAdmission
import MoltPython.Spec.ImportRegistryWrites
import MoltPython.Spec.FrameHomeReceipt
import MoltPython.Spec.DictKeyIdentity
import MoltPython.Spec.BufferCustody
import MoltPython.Spec.PathProtocol
import MoltPython.Spec.BufferGeometry
import MoltPython.Spec.FieldReceipt

open Lean
open MoltPython.Spec

private def response (args : Json) : Except String Json := do
  let version ← args.getObjValAs? Nat "version"
  if version != 1 then throw "unsupported spec version"
  let operation ← args.getObjValAs? String "operation"
  let outputs ←
    match operation with
    | "expression.eval" => args.getObjValAs? (List Json) "inputs" >>= expressionOutputs
    | "expression.compare_trace" => args.getObjValAs? (List Json) "inputs" >>= comparisonOutputs
    | "expression.bool_trace" => args.getObjValAs? (List Json) "inputs" >>= booleanOutputs
    | "expression.bool_flow" => args.getObjValAs? (List Json) "inputs" >>= booleanFlowOutputs
    | "expression.rich_compare" => args.getObjValAs? (List Json) "inputs" >>= richComparisonOutputs
    | "builtin.keyed_extremum" => args.getObjValAs? (List Json) "inputs" >>= keyedExtremumOutputs
    | "builtin.parallel_zip" => args.getObjValAs? (List Json) "inputs" >>= parallelZipOutputs
    | "builtin.parallel_zip_state" => args.getObjValAs? (List Json) "inputs" >>= parallelZipStateOutputs
    | "builtin.parallel_zip_retirement" => args.getObjValAs? (List Json) "inputs" >>= parallelZipRetirementOutputs
    | "builtin.parallel_map" => args.getObjValAs? (List Json) "inputs" >>= parallelMapOutputs
    | "builtin.parallel_map_state" => args.getObjValAs? (List Json) "inputs" >>= parallelMapStateOutputs
    | "builtin.parallel_map_resume" => args.getObjValAs? (List Json) "inputs" >>= parallelMapResumeOutputs
    | "builtin.parallel_map_reentrant" => args.getObjValAs? (List Json) "inputs" >>= parallelMapReentrantOutputs
    | "sequence.bytearray_repeat_storage" => args.getObjValAs? (List Json) "inputs" >>= SequenceRepeatAdmission.byteStorageOutputs
    | "sequence.list_repeat_storage" => args.getObjValAs? (List Json) "inputs" >>= SequenceRepeatAdmission.storageOutputs
    | "sequence.repeat_admission" => args.getObjValAs? (List Json) "inputs" >>= SequenceRepeatAdmission.outputs
    | "builtin.next_protocol" => args.getObjValAs? (List Json) "inputs" >>= NextProtocol.outputs
    | "builtin.zip_step" => args.getObjValAs? (List Json) "inputs" >>= ZipProtocol.outputs
    | "sequence.bytearray_extend" => args.getObjValAs? (List Json) "inputs" >>= BytearrayExtend.outputs
    | "builtin.truth_fold" => args.getObjValAs? (List Json) "inputs" >>= TruthFold.outputs
    | "builtin.filter_protocol" => args.getObjValAs? (List Json) "inputs" >>= FilterProtocol.outputs
    | "builtin.filter_reduction" => args.getObjValAs? (List Json) "inputs" >>= FilterProtocol.reductionOutputs
    | "builtin.callable_iterator" => args.getObjValAs? (List Json) "inputs" >>= CallableIterator.outputs
    | "builtin.callable_iterator_reduce" => args.getObjValAs? (List Json) "inputs" >>= CallableIterator.reductionOutputs
    | "builtin.async_iterator_boundaries" => args.getObjValAs? (List Json) "inputs" >>= AsyncIterationBoundary.outputs
    | "builtin.int_conversion" => args.getObjValAs? (List Json) "inputs" >>= IntConversion.outputs
    | "builtin.enumerate_protocol" => args.getObjValAs? (List Json) "inputs" >>= EnumerateProtocol.outputs
    | "builtin.enumerate_reduction" => args.getObjValAs? (List Json) "inputs" >>= EnumerateProtocol.reductionOutputs
    | "builtin.reverse_sequence" => args.getObjValAs? (List Json) "inputs" >>= ReverseSequence.outputs
    | "builtin.reverse_sequence_state" => args.getObjValAs? (List Json) "inputs" >>= ReverseSequence.stateOutputs
    | "builtin.forward_sequence_state" => args.getObjValAs? (List Json) "inputs" >>= ForwardSequence.outputs
    | "builtin.reverse_sequence_length_hint" => args.getObjValAs? (List Json) "inputs" >>= ReverseSequence.hintOutputs
    | "builtin.reverse_sequence_reentrant_item" => args.getObjValAs? (List Json) "inputs" >>= ReverseSequence.reentrantItemOutputs
    | "expression.formatted_field" => args.getObjValAs? (List Json) "inputs" >>= FormattedField.outputs
    | "builtin.format_dispatch" => args.getObjValAs? (List Json) "inputs" >>= FormatDispatch.outputs
    | "math.fsum_reduction" => args.getObjValAs? (List Json) "inputs" >>= FsumReduction.outputs
    | "math.sumprod_lifecycle" => args.getObjValAs? (List Json) "inputs" >>= SumProdLifecycle.outputs
    | "statistics.fmean_weighted_custody" => args.getObjValAs? (List Json) "inputs" >>= FMeanCustody.outputs
    | "statistics.fmean_unweighted_custody" => args.getObjValAs? (List Json) "inputs" >>= FMeanCustody.Unweighted.outputs
    | "math.dist_custody" => args.getObjValAs? (List Json) "inputs" >>= DistCustody.outputs
    | "tuple.failure_custody" => args.getObjValAs? (List Json) "inputs" >>= TupleFailureCustody.outputs
    | "math.prod_lifecycle" => args.getObjValAs? (List Json) "inputs" >>= ProductLifecycle.outputs
    | "builtin.sum_lifecycle" => args.getObjValAs? (List Json) "inputs" >>= SumLifecycle.outputs
    | "builtin.sum_compensated" => args.getObjValAs? (List Json) "inputs" >>= SumCompensated.outputs
    | "math.integral_dispatch" => args.getObjValAs? (List Json) "inputs" >>= RoundDispatch.integralOutputs
    | "builtin.round_dispatch" => args.getObjValAs? (List Json) "inputs" >>= RoundDispatch.outputs
    | "builtin.hash_dispatch" => args.getObjValAs? (List Json) "inputs" >>= HashDispatch.outputs
    | "builtin.tuple_hash_custody" => args.getObjValAs? (List Json) "inputs" >>= TupleHashCustody.outputs
    | "tuple.index_custody" => args.getObjValAs? (List Json) "inputs" >>= TupleIndex.outputs
    | "itertools.islice_custody" => args.getObjValAs? (List Json) "inputs" >>= IsliceCustody.outputs
    | "itertools.islice_constructor" => args.getObjValAs? (List Json) "inputs" >>= IsliceCustody.Constructor.outputs
    | "itertools.predicate_iterator" => args.getObjValAs? (List Json) "inputs" >>= PredicateIterator.requestOutputs
    | "itertools.source_proxy" => args.getObjValAs? (List Json) "inputs" >>= PredicateIterator.proxyOutputs
    | "itertools.cycle_source_release" => args.getObjValAs? (List Json) "inputs" >>= Cycle.requestOutputs
    | "itertools.groupby_custody" => args.getObjValAs? (List Json) "inputs" >>= GroupBy.requestOutputs
    | "itertools.batched_custody" => args.getObjValAs? (List Json) "inputs" >>= Batched.requestOutputs
    | "itertools.pairwise_custody" => args.getObjValAs? (List Json) "inputs" >>= Pairwise.requestOutputs
    | "itertools.pairwise_result_lifetime" => args.getObjValAs? (List Json) "inputs" >>= Pairwise.custodyOutputs
    | "itertools.pairwise_cache_gc" => args.getObjValAs? (List Json) "inputs" >>= Pairwise.graphOutputs
    | "itertools.batched_construction" => args.getObjValAs? (List Json) "inputs" >>= Batched.constructionOutputs
    | "itertools.accumulate_custody" => args.getObjValAs? (List Json) "inputs" >>= AccumulateCustody.requestOutputs
    | "itertools.tee_frontier" => args.getObjValAs? (List Json) "inputs" >>= TeeFrontier.requestOutputs
    | "itertools.tee_block_retirement" => args.getObjValAs? (List Json) "inputs" >>= TeeFrontier.retirementOutputs
    | "itertools.compress_custody" => args.getObjValAs? (List Json) "inputs" >>= Compress.requestOutputs
    | "text.surrogatepass_encoding" => args.getObjValAs? (List Json) "inputs" >>= MoltPython.EncodedText.SurrogatePass.outputs
    | "builtin.character_protocol" => args.getObjValAs? (List Json) "inputs" >>= CharacterProtocol.outputs
    | "bytes.hex_protocol" => args.getObjValAs? (List Json) "inputs" >>= BytesHexProtocol.outputs
    | "bytes.fromhex_protocol" => args.getObjValAs? (List Json) "inputs" >>= BytesFromHex.outputs
    | "bytes.affix_identity" => args.getObjValAs? (List Json) "inputs" >>= BinaryAffix.outputs
    | "bytes.padding_identity" => args.getObjValAs? (List Json) "inputs" >>= BinaryPadding.outputs
    | "bytes.affix_buffer_admission" => args.getObjValAs? (List Json) "inputs" >>= BinaryAffix.bufferOutputs
    | "str.partition_custody" => args.getObjValAs? (List Json) "inputs" >>= MoltStringPartition.outputs
    | "sequence.splitlines_exact" => args.getObjValAs? (List Json) "inputs" >>= SplitLines.outputs
    | "bytes.identity_exact_octet" => args.getObjValAs? (List Json) "inputs" >>= ByteIdentity.outputs
    | "str.translate_custody" => args.getObjValAs? (List Json) "inputs" >>= MoltStringTranslate.outputs
    | "builtin.str_join_custody" => args.getObjValAs? (List Json) "inputs" >>= StringJoin.outputs
    | "list.search_custody" => args.getObjValAs? (List Json) "inputs" >>= ListSearchCustody.outputs
    | "dict.update_admission" => args.getObjValAs? (List Json) "inputs" >>= DictUpdate.outputs
    | "dict.union_admission" => args.getObjValAs? (List Json) "inputs" >>= DictUpdate.unionOutputs
    | "dict.union_mixed_slots" => args.getObjValAs? (List Json) "inputs" >>= DictUpdate.mixedSlotOutputs
    | "heapq.merge_demand" => args.getObjValAs? (List Json) "inputs" >>= HeapMergeDemand.outputs
    | "heapq.merge_callback_admission" => args.getObjValAs? (List Json) "inputs" >>= HeapMergeDemand.faultOutputs
    | "heapq.merge_tail_delegation" => args.getObjValAs? (List Json) "inputs" >>= HeapMergeTail.outputs
    | "heapq.selection_clipped" => args.getObjValAs? (List Json) "inputs" >>= HeapSelection.outputs false
    | "heapq.selection_unclipped" => args.getObjValAs? (List Json) "inputs" >>= HeapSelection.outputs true
    | "heapq.pushpop_custody" => args.getObjValAs? (List Json) "inputs" >>= HeapPushPopCustody.outputs
    | "heapq.replace_custody" => args.getObjValAs? (List Json) "inputs" >>= HeapReplaceCustody.outputs
    | "heapq.replace_retirement" => args.getObjValAs? (List Json) "inputs" >>= HeapReplaceCustody.retirementOutputs
    | "dict.fromkeys_custody" => args.getObjValAs? (List Json) "inputs" >>= DictFromKeys.outputs
    | "set.update_publication" => args.getObjValAs? (List Json) "inputs" >>= SetDisjointness.Update.outputs
    | "set.disjointness" => args.getObjValAs? (List Json) "inputs" >>= SetDisjointness.outputs
    | "set.result_custody" => args.getObjValAs? (List Json) "inputs" >>= MoltSetResultCustody.outputs
    | "builtin.range" => args.getObjValAs? (List Json) "inputs" >>= RangeProtocol.outputs
    | "builtin.range_slice" => args.getObjValAs? (List Json) "inputs" >>= RangeProtocol.sliceOutputs
    | "builtin.slice_indices" => args.getObjValAs? (List Json) "inputs" >>= RangeProtocol.indicesOutputs
    | "builtin.range_index" => args.getObjValAs? (List Json) "inputs" >>= RangeProtocol.scalarOutputs
    | "builtin.range_hash_geometry" => args.getObjValAs? (List Json) "inputs" >>= RangeProtocol.HashGeometry.outputs
    | "builtin.bytes_membership" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.membershipOutputs
    | "builtin.bytes_construction" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.constructionOutputs
    | "builtin.bytes_join_custody" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.joinOutputs
    | "stdlib.fspath" => args.getObjValAs? (List Json) "inputs" >>= PathProtocol.outputs
    | "stdlib.open_path_custody" => args.getObjValAs? (List Json) "inputs" >>= PathProtocol.openOutputs
    | "stdlib.fd_custody" => args.getObjValAs? (List Json) "inputs" >>= PathProtocol.descriptorOutputs
    | "exception.notes_custody" => args.getObjValAs? (List Json) "inputs" >>= ExceptionNotes.outputs
    | "exception.state_restoration" => args.getObjValAs? (List Json) "inputs" >>= ExceptionState.outputs
    | "stdlib.directory_error_fields" => args.getObjValAs? (List Json) "inputs" >>= PathProtocol.directoryErrorOutputs
    | "control.finally_exception" => args.getObjValAs? (List Json) "inputs" >>= finallyExceptionOutputs
    | "control.repeated_raise" => args.getObjValAs? (List Json) "inputs" >>= repeatedRaiseOutputs
    | "control.delivered_finally" => args.getObjValAs? (List Json) "inputs" >>= deliveredFinallyOutputs
    | "control.handled_activation" => args.getObjValAs? (List (List Json)) "inputs" >>= handledActivationOutputs
    | "state.exact_list" => args.getObjValAs? (List (List Json)) "inputs" >>= listStoreOutputs
    | "state.closure_cell" => args.getObjValAs? (List (List Json)) "inputs" >>= cellStoreOutputs
    | "state.function_code_mask" => args.getObjValAs? (List Json) "inputs" >>= functionCodeMaskOutputs
    | "call.bind" => args.getObjValAs? (List Json) "inputs" >>= callBindingOutputs
    | "call.captured_defaults" => args.getObjValAs? (List Json) "inputs" >>= capturedDefaultsOutputs
    | "call.expand_keywords" => args.getObjValAs? (List Json) "inputs" >>= keywordExpansionOutputs
    | "call.expand_positionals" => args.getObjValAs? (List Json) "inputs" >>= positionalExpansionOutputs
    | "call.expand_mixed" => args.getObjValAs? (List Json) "inputs" >>= mixedExpansionOutputs
    | "comprehension.materialized" => args.getObjValAs? (List Json) "inputs" >>= comprehensionOutputs
    | "comprehension.generator" => args.getObjValAs? (List Json) "inputs" >>= generatorExpressionOutputs
    | "builtin.truth_reduction" => args.getObjValAs? (List Json) "inputs" >>= TruthReduction.outputs
    | "list.extend_protocol" => args.getObjValAs? (List Json) "inputs" >>= listExtendOutputs
    | "list.reinitialize" => args.getObjValAs? (List Json) "inputs" >>= listReinitializeOutputs
    | "comprehension.chain" => args.getObjValAs? (List Json) "inputs" >>= comprehensionChainOutputs
    | "generator.control" => args.getObjValAs? (List Json) "inputs" >>= generatorControlOutputs
    | "generator.delegation" => args.getObjValAs? (List Json) "inputs" >>= generatorDelegationOutputs
    | "generator.async_awaitable" => args.getObjValAs? (List Json) "inputs" >>= asyncGeneratorOutputs
    | "generator.async_cancellation" => args.getObjValAs? (List Json) "inputs" >>= asyncGeneratorCancellationOutputs
    | "generator.async_finalization" => args.getObjValAs? (List Json) "inputs" >>= asyncGeneratorFinalizationOutputs
    | "exception.group_notes_custody" => args.getObjValAs? (List Json) "inputs" >>= exceptionGroupNotesOutputs
    | "exception.group_partition" => args.getObjValAs? (List Json) "inputs" >>= exceptionGroupOutputs
    | "exception.group_reintegration" => args.getObjValAs? (List Json) "inputs" >>= exceptionReintegrationOutputs
    | "exception.group_naked" => args.getObjValAs? (List Json) "inputs" >>= nakedExceptionOutputs
    | "exception.group_split_dispatch" => args.getObjValAs? (List Json) "inputs" >>= splitDispatchOutputs
    | "exception.group_selector_custody" => args.getObjValAs? (List Json) "inputs" >>= selectorCustodyOutputs
    | "context.special_lookup" => args.getObjValAs? (List Json) "inputs" >>= contextSpecialLookupOutputs
    | "context.manager_lifecycle" => args.getObjValAs? (List Json) "inputs" >>= contextProtocolOutputs
    | "context.async_manager_lifecycle" => args.getObjValAs? (List Json) "inputs" >>= asyncContextOutputs
    | "context.async_cancel" => args.getObjValAs? (List Json) "inputs" >>= asyncContextCancelOutputs
    | "context.async_task_cancel" => args.getObjValAs? (List Json) "inputs" >>= asyncContextTaskCancelOutputs
    | "asyncio.cancelled_observers" => args.getObjValAs? (List Json) "inputs" >>= cancelledObserverOutputs
    | "state.context_token" => args.getObjValAs? (List (List Json)) "inputs" >>= contextTokenOutputs
    | "state.context_token_manager" => args.getObjValAs? (List Json) "inputs" >>= contextTokenManagerOutputs
    | "state.context_run" => args.getObjValAs? (List Json) "inputs" >>= contextRunOutputs
    | "object.descriptor_read" => args.getObjValAs? (List Json) "inputs" >>= descriptorReadOutputs
    | "object.attribute_retirement" => args.getObjValAs? (List Json) "inputs" >>= attributeRetirementOutputs
    | "object.metaclass_snapshot" => args.getObjValAs? (List Json) "inputs" >>= metaclassSnapshotOutputs
    | "syntax.augmented_slice" => args.getObjValAs? (List Json) "inputs" >>= augmentedSliceOutputs
    | "syntax.slice_constant_scope" => args.getObjValAs? (List Json) "inputs" >>= sliceConstantScopeOutputs
    | "syntax.augmented_target" => args.getObjValAs? (List Json) "inputs" >>= augmentedTargetOutputs
    | "syntax.fixed_assignment" => args.getObjValAs? (List Json) "inputs" >>= fixedAssignmentOutputs
    | "syntax.nested_assignment" => args.getObjValAs? (List Json) "inputs" >>= nestedAssignmentOutputs
    | "syntax.nested_delete" => args.getObjValAs? (List Json) "inputs" >>= nestedDeleteOutputs
    | "control.handler_target" => args.getObjValAs? (List Json) "inputs" >>= handlerTargetOutputs
    | "control.handler_suspension" => args.getObjValAs? (List Json) "inputs" >>= handlerSuspensionOutputs
    | "control.handler_selection" => args.getObjValAs? (List Json) "inputs" >>= handlerSelectionOutputs
    | "control.assertion" => args.getObjValAs? (List Json) "inputs" >>= assertionOutputs
    | "object.class_descriptor_read" => args.getObjValAs? (List Json) "inputs" >>= classDescriptorReadOutputs
    | "object.descriptor_write" => args.getObjValAs? (List Json) "inputs" >>= descriptorWriteOutputs
    | "object.optional_attribute" => args.getObjValAs? (List Json) "inputs" >>= optionalAttributeOutputs
    | "object.fallback_capture" => args.getObjValAs? (List Json) "inputs" >>= fallbackCaptureOutputs
    | "object.class_hooks" => args.getObjValAs? (List Json) "inputs" >>= classHookOutputs
    | "class.subscription" => args.getObjValAs? (List Json) "inputs" >>= classIndexOutputs
    | "object.class_keywords" => args.getObjValAs? (List Json) "inputs" >>= classKeywordOutputs
    | "object.class_bases" => args.getObjValAs? (List Json) "inputs" >>= baseReplacementOutputs
    | "object.class_cell" => args.getObjValAs? (List Json) "inputs" >>= classCellOutputs
    | "object.super_frame" => args.getObjValAs? (List Json) "inputs" >>= superFrameOutputs
    | "object.reflected_after_forward" => args.getObjValAs? (List Json) "inputs" >>= postForwardDispatchOutputs
    | "object.reflected_class_priority" => args.getObjValAs? (List Json) "inputs" >>= reflectedClassPriorityOutputs
    | "object.power_dispatch" => args.getObjValAs? (List Json) "inputs" >>= powerDispatchOutputs
    | "object.reflected_dispatch" => args.getObjValAs? (List Json) "inputs" >>= reflectedDispatchOutputs
    | "object.inplace_dispatch" => args.getObjValAs? (List Json) "inputs" >>= inplaceDispatchOutputs
    | "object.class_annotations" => args.getObjValAs? (List Json) "inputs" >>= classAnnotationOutputs
    | "dict.key_identity" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.outputs
    | "dict.popitem_custody" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.PopItem.outputs
    | "dict.setdefault_callbacks" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.SetDefault.outputs
    | "dict.missing" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.missingOutputs
    | "dict.reentrant" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.reentrantOutputs
    | "dict.view_refresh" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.viewRefreshOutputs
    | "dict.items_membership" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.ItemMembership.outputs
    | "dict.iterator" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.iteratorOutputs
    | "set.iterator" => args.getObjValAs? (List Json) "inputs" >>= DictKeyIdentity.setIteratorOutputs
    | "buffer.custody" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.outputs
    | "buffer.hooks" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.hookOutputs
    | "buffer.release_origin" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.originOutputs
    | "buffer.acquire" => args.getObjValAs? (List Json) "inputs" >>= BufferCustody.acquireOutputs
    | "buffer.strided_write" => args.getObjValAs? (List Json) "inputs" >>= BufferGeometry.outputs
    | "buffer.view_values" => args.getObjValAs? (List Json) "inputs" >>= BufferGeometry.viewValuesOutputs
    | "tir.frame_home_receipt" => args.getObjValAs? (List Json) "inputs" >>= FrameHomeReceipt.outputs
    | "import.from_resolution" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.resolutionOutputs
    | "import.from_bindings" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.bindingOutputs
    | "import.body_rollback" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.bodyRollbackOutputs
    | "import.from_metadata" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.outputs
    | "import.statement_hook" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.StatementHook.outputs
    | "import.registry_selection" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.registryOutputs
    | "import.dotted_child_admission" => args.getObjValAs? (List Json) "inputs" >>= MoltImportAdmission.outputs
    | "import.dotted_parent_reload" => args.getObjValAs? (List Json) "inputs" >>= MoltImportAdmission.registryOutputs
    | "importlib.live_registry_writes" => args.getObjValAs? (List Json) "inputs" >>= ImportRegistryWrites.outputs
    | "import.busy_child" => args.getObjValAs? (List Json) "inputs" >>= MoltImportAdmission.busyOutputs
    | "import.loader_transaction" => args.getObjValAs? (List Json) "inputs" >>= MoltImportAdmission.LoaderTransaction.outputs
    | "import.registry_get" => args.getObjValAs? (List Json) "inputs" >>= ImportFromMetadata.registryGetOutputs
    | "expression.bytes_percent_payload" => args.getObjValAs? (List (List String)) "inputs" >>= BytesPercent.outputs
    | "stdlib.weakref_proxy" => args.getObjValAs? (List (List String)) "inputs" >>= WeakrefObservation.proxyOutputs
    | "stdlib.weakref_observation" => args.getObjValAs? (List (List String)) "inputs" >>= WeakrefObservation.outputs
    | "stdlib.deepcopy_entry" => args.getObjValAs? (List Json) "inputs" >>= DeepcopyEntry.outputs
    | "stdlib.deepcopy_completion" => args.getObjValAs? (List Json) "inputs" >>= DeepcopyCompletion.outputs
    | "stdlib.bisect_protocol" => args.getObjValAs? (List Json) "inputs" >>= bisectProtocolOutputs
    | "pattern.mapping_keys" => args.getObjValAs? (List Json) "inputs" >>= mappingMatchOutputs
    | "pattern.collection_marker" => args.getObjValAs? (List Json) "inputs" >>= collectionMarkerOutputs
    | "pattern.mapping_rest" => args.getObjValAs? (List Json) "inputs" >>= mappingRestOutputs
    | "pattern.sequence_unpack" => args.getObjValAs? (List Json) "inputs" >>= sequenceMatchOutputs
    | "list.slice_rhs_custody" => args.getObjValAs? (List Json) "inputs" >>= listSliceRhsOutputs
    | "list.sort_custody" => args.getObjValAs? (List Json) "inputs" >>= sortCustodyOutputs
    | "list.clear_publication" => args.getObjValAs? (List Json) "inputs" >>= listClearPublicationOutputs
    | "list.slice_heap" => args.getObjValAs? (List Json) "inputs" >>= sliceHeapOutputs
    | "sequence.fast_materialization_failures" => args.getObjValAs? (List Json) "inputs" >>= fastMaterializationFailureOutputs
    | "tuple.slice_identity" => args.getObjValAs? (List Json) "inputs" >>= tupleSliceOutputs
    | "pattern.capture_publication" => args.getObjValAs? (List Json) "inputs" >>= matchCaptureOutputs
    | "pattern.class_admission" => args.getObjValAs? (List Json) "inputs" >>= classAdmissionOutputs
    | "pattern.class_attributes" => args.getObjValAs? (List Json) "inputs" >>= classPatternOutputs
    | "sequence.starred_unpack" => args.getObjValAs? (List Json) "inputs" >>= starredUnpackOutputs
    | "compiler.field_receipt" => args.getObjValAs? (List Json) "inputs" >>= fieldReceiptOutputs
    | "context.exitstack_registration" => args.getObjValAs? (List Json) "inputs" >>= exitStackRegistrationOutputs
    | "context.manager_stack" => args.getObjValAs? (List Json) "inputs" >>= managerStackOutputs
    | "process.exit_result" => args.getObjValAs? (List Json) "inputs" >>= exitResultOutputs
    | "process.exit" => args.getObjValAs? (List Json) "inputs" >>= processExitOutputs
    | "control.finally" => args.getObjValAs? (List (Json × Json)) "inputs" >>= finallyOutputs
    | "math.frexp_binary64" => args.getObjValAs? (List Json) "inputs" >>= FloatFrexp.outputs
    | "math.sign_class_binary64" => args.getObjValAs? (List Json) "inputs" >>= FloatSignClass.outputs
    | "cmath.isclose_before_norm" => args.getObjValAs? (List Json) "inputs" >>= ComplexCloseness.outputs
    | "cmath.isclose_admission" => args.getObjValAs? (List Json) "inputs" >>= ComplexCloseness.Admission.outputs
    | "annotation.cache_publication" => args.getObjValAs? (List Json) "inputs" >>= AnnotationCachePublication.outputs
    | "cmath.log_boundary" => args.getObjValAs? (List Json) "inputs" >>= ComplexLog.outputs
    | "cmath.log_nonfinite_route" => args.getObjValAs? (List Json) "inputs" >>= ComplexLog.Nonfinite.outputs
    | "cmath.rect_boundary" => args.getObjValAs? (List Json) "inputs" >>= ComplexRect.outputs
    | "cmath.complex_radius_boundary" => args.getObjValAs? (List Json) "inputs" >>= ComplexRadius.outputs
    | "math.ulp_binary64" => args.getObjValAs? (List Json) "inputs" >>= FloatUlp.outputs
    | "math.nextafter_steps_binary64" => args.getObjValAs? (List Json) "inputs" >>= FloatNextAfter.outputs
    | "math.fmod_binary64" => args.getObjValAs? (List Json) "inputs" >>= FloatFmod.outputs
    | "math.modf_binary64" => args.getObjValAs? (List Json) "inputs" >>= ModfBits.outputs
    | "math.gcd_lcm_exact_ints" => args.getObjValAs? (List Json) "inputs" >>= GcdLcm.outputs
    | "math.gcd_lcm_index_protocol" => args.getObjValAs? (List Json) "inputs" >>= GcdLcm.indexOutputs
    | "math.remainder" => args.getObjValAs? (List Json) "inputs" >>= MathRemainder.outputs
    | "set.pop_observation" => args.getObjValAs? (List Json) "inputs" >>= SetPop.outputs
    | "bytes.expandtabs_columns" => args.getObjValAs? (List Json) "inputs" >>= BinaryExpandTabs.outputs
    | "number.int_bit_measures" => args.getObjValAs? (List Json) "inputs" >>= IntBitMeasures.outputs
    | "number.int_byte_conversion" => args.getObjValAs? (List Json) "inputs" >>= IntByteConversion.outputs
    | "number.float_int_compare" => args.getObjValAs? (List Json) "inputs" >>= FloatIntCompare.outputs
    | "int.modular_power" => args.getObjValAs? (List Json) "inputs" >>= ModularPower.outputs
    | "number.combinatorial_selection" => args.getObjValAs? (List Json) "inputs" >>= CombinatorialSelection.outputs
    | "math.factorial_exact_lp64" => args.getObjValAs? (List Json) "inputs" >>= Factorial.outputs
    | "number.integer_sqrt" => args.getObjValAs? (List Json) "inputs" >>= IntegerSqrt.outputs
    | "int.divmod" => do
      let inputs ← args.getObjValAs? (List (Int × Int)) "inputs"
      pure (inputs.map fun (a, b) =>
        match intDivMod a b with
        | .ok qr => Json.mkObj [("return", toJson qr)]
        | .error .zeroDivision => Json.mkObj [("raise", toJson "ZeroDivisionError")])
    | _ => throw "operation is not covered by this spec"
  return Json.mkObj [("version", toJson version), ("outputs", toJson outputs)]

def main (args : List String) : IO UInt32 := do
  match args with
  | [file] =>
    try
      let input ← IO.FS.readFile file
      let output ← IO.ofExcept (Json.parse input >>= response)
      IO.println output.compress
      return 0
    catch e =>
      IO.eprintln s!"invalid Python spec request: {e}"
      return 2
  | _ =>
    IO.eprintln "usage: python_spec REQUEST.json"
    return 2
