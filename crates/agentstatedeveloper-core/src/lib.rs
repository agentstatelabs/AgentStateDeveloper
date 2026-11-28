//! agentstatedeveloper-core — Core traits, schema, and ASG-backed
//! implementations for AgentStateDeveloper.
//!
//! This crate is language-agnostic. Language adapters live in sibling
//! crates (e.g., `agentstatedeveloper-python`).

pub mod adapter;
pub mod audit;
pub mod brief;
pub mod caches;
pub mod calibration;
pub mod candidates;
pub mod community;
pub mod conclusions_export;
pub mod context;
pub mod contracts;
pub mod cross_service;
pub mod dataflow;
pub mod doc_adapters;
pub mod edge_confidence;
pub mod effects;
pub mod engine;
pub mod error;
pub mod feedback;
pub mod gc;
pub mod help;
pub mod hub_sync;
pub mod index;
pub mod index_pipeline;
pub mod judged;
pub mod judgment_merge;
pub mod layout;
pub mod ledger;
mod ledger_dupes;
pub mod ledger_integrity;
pub mod map;
pub mod overview;
pub mod paths;
pub mod policy;
pub mod prepare_change;
pub mod rebind;
pub mod recipes;
pub mod registry;
pub mod repair;
pub mod schema;
pub mod scorecard;
pub mod scratch;
pub mod search_fts;
pub mod ser_helpers;
pub mod sidecar;
pub mod sidecar_config;
mod stale;
pub mod store_id;
mod subtree;
pub mod symbol;
pub mod test_summary;
pub mod thinking;
pub mod transitive;
pub mod trust;
pub mod workflow;

pub use adapter::{
    CallEdge, DynamicDispatchHint, LanguageAdapter, ParsedSymbol, UnresolvedCall, WorkspaceSymbols,
};
pub use audit::{
    AuditEvent, AuditSink, HASH_PREFIX, NullSink, emit_audit, event_types, read_jsonl,
};
pub use candidates::{
    FeedbackImpact, FeedbackMetrics, FeedbackState, RecoverySuggestion, UncertaintyReason,
    UncertaintyReport, apply_feedback_adjustments, apply_file_scope_feedback, build_feedback_state,
    build_feedback_state_from_entries, compute_uncertainty, confidence_reason, confidence_scores,
    detect_ambiguous_tokens, detect_confidence_warnings, detect_possible_misses,
    explain_feedback_impacts, explain_match, find_candidates, glob_match, in_memory_score,
    in_memory_score_with_text, in_memory_scored_symbols, kind_str, load_exclude_sets,
    load_scope_aliases, matches_any_path_glob, parse_query, query_tokens, resolve_exclude_set,
    resolve_scope, result_bucket, suggest_better_queries, suggest_scoped_queries,
};
pub use community::detect_communities;
pub use context::assemble_symbol_context;
pub use cross_service::{
    CrossServiceEdge, DetectedEndpoint, Direction, EndpointRef, ServiceEndpoint, ServiceManifest,
    Transport, contract_hash, endpoints_from_tree, federated_edges, http_contract, match_edges,
    normalize_repo_id, pubsub_contract, resolve_repo_id,
};
pub use dataflow::{
    DataFlowEdge, DataFlowKind, DetectedDataFlow, edges_from_tree, parse_params, resolve_edge,
};
pub use doc_adapters::{adapt_document, is_doc_file};
pub use edge_confidence::EdgeEvidence;
pub use effects::{AsgEffectStore, EffectStore, list_all_effect_decls};
pub use engine::{CacheWarmSummary, Engine};
pub use error::{AsdError, Result};
pub use feedback::{
    AsgFeedbackStore, DEFAULT_FEEDBACK_HALF_LIFE_DAYS, FeedbackStore, decay_factor, decay_for_entry,
};
pub use index::{AsgIndexStore, IndexStore};
pub use index_pipeline::{CollectResult, IndexSummary, collect_source_files, run_index};
pub use ledger::{
    ApprovalOutcome, AsgLedgerStore, LedgerStore, RatifyOps, ReviewOutcome, detect_orphaned_entries,
};
pub use ledger_integrity::{
    LedgerCounts, LedgerRestoreReport, ledger_counts, missing_ledger_entries,
    restore_missing_ledger_entries,
};
pub use overview::{architecture_overview, build_id_map, dead_code_report, endpoints_report};
pub use policy::{
    Decision, FilePolicyGate, PermissivePolicyGate, PolicyFile, PolicyGate, PolicyRule, Situation,
    actions,
};
pub use prepare_change::{
    CLIFF_RATIO_THRESHOLD, CandidateAggregates, FILE_SCORE_FLOOR_RATIO, FileScoreTuple,
    aggregate_candidate_data, cliff_cutoff_index, dirty_files_for_change, explain_conflict_risk,
    file_score_floor, finalize_file_scores, propagate_caller_invariants,
};
pub use rebind::{RebindOutcome, rebind_ledger};
pub use repair::{
    IssueSeverity, RepairIssue, RepairReport, drop_orphaned_edge_refs, repair_asg,
    repair_asg_with_cache, scan_asg, scan_sidecar,
};
pub use schema::{
    ASD_PATH_PREFIX, ASD_SCHEMA_VERSION, Author, AuthorKind, ConclusionClass, Effect,
    EffectCategory, EffectDecl, Evidence, FeedbackEntry, FeedbackVerdict, LedgerEntry, LedgerKind,
    Mismatch, Position, Rebind, RoleTag, RuntimeEvidence, ScratchEntry, ScratchStatus, Symbol,
    SymbolKind, TransitiveEffect, Verification, VerificationSource, VerificationStatus,
};
pub use scratch::{AsgScratchStore, CleanFilter, ScratchFilter, ScratchStore};
pub use search_fts::{
    AGENT_DEFAULT_BUDGET, AnnotatedOwner, CoveringTest, FileRecency, FtsFilters, FtsHit,
    OwnerSignalSource, OwnershipSignal, ResolvedSymbol, SearchFtsDb, SymbolMeta, SymbolTier,
    classify_file_role, classify_layer, classify_layer_sym, derive_cold_hints,
    discover_symbol_ownership, estimate_tokens, extract_summary, fetch_all_test_file_paths,
    find_covering_tests, find_indexed_test_files, gather_recency, git_dirty_files, hybrid_boost,
    intent_focus, intent_layer_order, is_stopword, load_layer_overrides, parse_intent,
    propose_test_path, propose_test_stub, symbol_tier, test_files_for_source, trim_for_agent,
};
pub use search_fts::{DocHit, DocKind, SearchDoc, SearchDocsDb};
pub use search_fts::{
    SOFT_STALE_THRESHOLD_SECS, StaleSeverity, StaleWarning, compute_index_consistency,
    effect_detail_reason, format_age, stale_warning, stale_warning_classified,
};
pub use ser_helpers::{drop_empty_recursive, drop_empty_top_level};
pub use sidecar::{
    HydrateSummary, SidecarState, SyncSummary, hydrate_from_dir, hydrate_from_dir_with_cache,
    mark_fresh_reset, outdated_hooks, prune_sidecar, sidecar_lifecycle_state, sync_to_dir,
};
pub use symbol::{canonical_symbol_id, symbol_fingerprint};
pub use transitive::{declared_effect_blast_radius, propagate_transitive};
pub use trust::{DataQuality, TrustScore, TrustSignals, compute_trust_score};
pub use workflow::{
    EvidenceQuality, WorkflowSummary, append_workflow_session, detect_workflow,
    score_evidence_quality,
};
