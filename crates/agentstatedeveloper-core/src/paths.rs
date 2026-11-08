//! ASG path convention for ASD data.
//!
//! All ASD state lives under `/asd/v1/` inside an ASG repository.

pub const ASD_ROOT: &str = "/asd/v1";

pub fn clean(p: &str) -> String {
    p.trim_start_matches('/').replace("//", "/")
}

pub fn code_path(lang: &str, file: &str, symbol_fp: &str) -> String {
    format!("{}/code/{}/{}/{}", ASD_ROOT, lang, clean(file), symbol_fp)
}

pub fn qname_index_path(qname: &str) -> String {
    format!("{}/index/by-qname/{}", ASD_ROOT, qname)
}

pub fn callers_path(symbol_id: &str) -> String {
    format!("{}/index/callers/{}", ASD_ROOT, symbol_id)
}

pub fn callees_path(symbol_id: &str) -> String {
    format!("{}/index/callees/{}", ASD_ROOT, symbol_id)
}

pub fn effects_reverse_index_path(effect: &str, symbol_id: &str) -> String {
    format!("{}/index/effects-rev/{}/{}", ASD_ROOT, effect, symbol_id)
}

// ---------------------------------------------------------------------------
// Cross-service edge paths (t-002)
//
// Service endpoints (HTTP routes/clients, pub-sub emit/listen) are indexed by a
// hash of their normalized *contract key* so endpoints from any repo that share
// a contract collapse under one prefix — the cross-service analog of the
// effects-rev reverse index. The contract hash (not the raw key) is used as a
// path segment to keep keys path-safe (raw keys contain '/', ':', spaces).
// ---------------------------------------------------------------------------

/// All endpoints (local + imported) for one contract live under this prefix.
pub fn endpoint_contract_prefix(contract_hash: &str) -> String {
    format!("{}/index/endpoints/{}", ASD_ROOT, contract_hash)
}

/// A single endpoint record, namespaced by repo_id so same-contract endpoints
/// from different repos never collide.
pub fn endpoint_path(contract_hash: &str, repo_id: &str, symbol_id: &str) -> String {
    format!(
        "{}/index/endpoints/{}/{}/{}",
        ASD_ROOT, contract_hash, repo_id, symbol_id
    )
}

/// This repo's exported service manifest (the unit other repos import to match
/// contracts cross-repo).
pub fn service_manifest_path() -> String {
    format!("{}/meta/service-manifest", ASD_ROOT)
}

/// Per-edge runtime-confidence records (t-013), keyed by from→to symbol id.
/// Only `asd trace` writes them, so they are judgment (Plan W t-003): on the
/// judgment ref, under `edge-evidence/`. A store that isn't split keeps them
/// at [`legacy_edge_evidence_root`]; [`crate::layout::edge_evidence_root`]
/// says which.
pub fn edge_evidence_root() -> String {
    format!("{}/edge-evidence", ASD_ROOT)
}

/// Where edge evidence lived before Plan W, under `index/`, and where older
/// binaries still read it.
pub fn legacy_edge_evidence_root() -> String {
    format!("{}/index/edge-evidence", ASD_ROOT)
}

/// One edge's evidence record under `root`.
pub fn edge_evidence_path(root: &str, from_symbol_id: &str, to_symbol_id: &str) -> String {
    format!("{root}/{from_symbol_id}/{to_symbol_id}")
}

/// Every outgoing edge-evidence record for `from_symbol_id` under `root`.
pub fn edge_evidence_from_prefix(root: &str, from_symbol_id: &str) -> String {
    format!("{root}/{from_symbol_id}")
}

/// Root of the ledger tree: `<root>/<symbol_id>/<entry_id>`.
pub fn ledger_root() -> String {
    format!("{}/ledger", ASD_ROOT)
}

pub fn ledger_entry_path(symbol_id: &str, entry_id: &str) -> String {
    format!("{}/ledger/{}/{}", ASD_ROOT, symbol_id, entry_id)
}

pub fn ledger_symbol_path(symbol_id: &str) -> String {
    format!("{}/ledger/{}", ASD_ROOT, symbol_id)
}

pub fn effects_path(symbol_id: &str) -> String {
    format!("{}/effects/{}", ASD_ROOT, symbol_id)
}

/// The effects declared for a symbol by hand (Plan W t-003), on the judgment
/// ref.
pub fn effects_declared_path(symbol_id: &str) -> String {
    format!("{}/effects-declared/{}", ASD_ROOT, symbol_id)
}

/// The runtime and test evidence about a symbol's effects (Plan W t-003), on
/// the judgment ref.
pub fn effect_evidence_path(symbol_id: &str) -> String {
    format!("{}/evidence/{}", ASD_ROOT, symbol_id)
}

pub fn traces_path(symbol_id: &str, trace_id: &str) -> String {
    format!("{}/traces/{}/{}", ASD_ROOT, symbol_id, trace_id)
}

pub fn file_meta_path(file: &str) -> String {
    format!("{}/meta/files/{}", ASD_ROOT, clean(file))
}

/// Per-symbol provenance committed atomically with the parsed symbol record.
pub fn source_fingerprints_root() -> String {
    format!("{}/index/source-fingerprints", ASD_ROOT)
}

pub fn schema_version_path() -> String {
    format!("{}/meta/schema-version", ASD_ROOT)
}

pub fn rebind_path(from_symbol_id: &str) -> String {
    format!("{}/rebinds/{}", ASD_ROOT, from_symbol_id)
}

/// Reverse index: maps entry_id → symbol_id for O(1) find_entry in ratify.
/// Kept under a separate prefix (ledger-idx/) to avoid polluting tree walks
/// over the main ledger/ subtree.
pub fn ledger_index_root() -> String {
    format!("{}/ledger-idx", ASD_ROOT)
}

pub fn ledger_entry_index_path(entry_id: &str) -> String {
    format!("{}/ledger-idx/{}", ASD_ROOT, entry_id)
}

// ---------------------------------------------------------------------------
// Scratchpad paths
// ---------------------------------------------------------------------------

/// Root prefix for all scratch entries. Flat layout (not symbol-nested)
/// because scratch has multiple scoping dimensions (symbol, workflow, session).
pub fn scratch_root() -> &'static str {
    "/asd/v1/scratch"
}

/// Path for a single scratch entry.
pub fn scratch_entry_path(scratch_id: &str) -> String {
    format!("/asd/v1/scratch/{}", scratch_id)
}

// ---------------------------------------------------------------------------
// Feedback paths
// ---------------------------------------------------------------------------

pub fn feedback_entry_path(symbol_id: &str, entry_id: &str) -> String {
    format!("{}/feedback/{}/{}", ASD_ROOT, symbol_id, entry_id)
}

pub fn feedback_symbol_path(symbol_id: &str) -> String {
    format!("{}/feedback/{}", ASD_ROOT, symbol_id)
}

/// Resolved target ID -> caller ID -> parser call-site records.
pub fn call_sites_root() -> String {
    format!("{ASD_ROOT}/index/call-sites")
}
