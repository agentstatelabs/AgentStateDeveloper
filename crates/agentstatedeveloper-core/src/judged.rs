//! The judged-symbol table (DESIGN.md Plan W t-004).
//!
//! Judgment is filed under symbol ids, `canonical_symbol_id(qname, kind,
//! initial_file)`, and an id means something only next to an index. So the
//! judgment ref also records what each symbol it holds judgment about is:
//! `judged-symbols/<symbol_id>` = its qname, file, kind and language.
//!
//! - A reader with no index (a hub, CTXone) shows judgment by qname.
//! - A machine whose index files the same symbol under another id (its first
//!   index saw the symbol in another file) finds the judgment through the
//!   qname: [`Resolver`].
//!
//! The table follows the local index: [`refresh`] runs after each index and
//! when a store is split. A symbol the local index doesn't hold keeps the
//! record it had, which another machine may have written.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::IntentCategory;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{AsdError, Result};
use crate::paths;
use crate::schema::{Symbol, SymbolKind};

/// What a symbol with judgment is, on the judgment ref.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgedSymbol {
    pub symbol_id: String,
    pub qname: String,
    pub file: String,
    pub kind: SymbolKind,
    pub language: String,
    /// When this record was last written.
    pub at: DateTime<Utc>,
}

impl JudgedSymbol {
    fn from_symbol(s: &Symbol, at: DateTime<Utc>) -> Self {
        Self {
            symbol_id: s.symbol_id.clone(),
            qname: s.qname.clone(),
            file: s.file.clone(),
            kind: s.kind,
            language: s.language.clone(),
            at,
        }
    }

    /// Whether it describes `s` (ignoring `at`).
    fn describes(&self, s: &Symbol) -> bool {
        self.qname == s.qname
            && self.file == s.file
            && self.kind == s.kind
            && self.language == s.language
    }
}

/// Where the table lives on the judgment ref.
pub fn judged_symbols_root() -> String {
    format!("{}/judged-symbols", paths::ASD_ROOT)
}

fn tree(repo: &Repository, at: &str, path: &str) -> Map<String, Value> {
    match repo.get_tree(at, path) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// The table on `judgment_ref`, by symbol id.
pub fn read_table(repo: &Repository, judgment_ref: &str) -> BTreeMap<String, JudgedSymbol> {
    tree(repo, judgment_ref, &judged_symbols_root())
        .into_iter()
        .filter_map(|(sid, v)| Some((sid, serde_json::from_value(v).ok()?)))
        .collect()
}

/// Every symbol id `judgment_ref` holds judgment about: ledger, feedback,
/// declared effects, evidence, both ends of an evidenced edge, and both ends
/// of a rebind. A feedback verdict scoped to files (`fs_…`) names no symbol.
pub fn judged_ids(repo: &Repository, judgment_ref: &str) -> BTreeSet<String> {
    // A symbol node left empty (its last entry deleted) names no judgment.
    let keys = |dir: &str| {
        tree(repo, judgment_ref, &format!("{}/{dir}", paths::ASD_ROOT))
            .into_iter()
            .filter(|(_, v)| v.as_object().is_none_or(|m| !m.is_empty()))
            .map(|(k, _)| k)
            .collect::<Vec<_>>()
    };
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for dir in ["ledger", "feedback", "effects-declared", "evidence"] {
        ids.extend(keys(dir).into_iter().filter(|k| !k.starts_with("fs_")));
    }
    for (from, to) in tree(repo, judgment_ref, &paths::edge_evidence_root()) {
        ids.insert(from);
        if let Value::Object(to) = to {
            ids.extend(to.keys().cloned());
        }
    }
    for (from, rebind) in tree(repo, judgment_ref, &format!("{}/rebinds", paths::ASD_ROOT)) {
        ids.insert(from);
        if let Some(to) = rebind.get("to_symbol_id").and_then(Value::as_str) {
            ids.insert(to.to_string());
        }
    }
    ids
}

/// What [`refresh`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RefreshCounts {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

/// Bring the table up to date with the local index (`id_map`: symbol id →
/// symbol), in one commit on the judgment ref when anything changed: a
/// record for each judged symbol the index holds, and none for a symbol no
/// judgment names any more. A store that isn't split has no table.
pub fn refresh(repo: &Repository, id_map: &HashMap<String, Symbol>) -> Result<RefreshCounts> {
    let judgment_ref = crate::layout::JUDGMENT_REF;
    if !crate::layout::has_judgment_ref(repo) {
        return Ok(RefreshCounts::default());
    }
    let (spec, fork) = crate::subtree::speculate_at_head(repo, judgment_ref, "asd-judged-symbols")?;
    let staged = (|| -> Result<(RefreshCounts, Map<String, Value>)> {
        let ids = judged_ids(repo, &fork);
        let mut table = crate::subtree::read_seed(repo, &fork, &judged_symbols_root())?;
        let mut counts = RefreshCounts::default();
        let now = Utc::now();
        for sid in &ids {
            let Some(sym) = id_map.get(sid) else {
                continue;
            };
            let current = table
                .get(sid)
                .and_then(|v| serde_json::from_value::<JudgedSymbol>(v.clone()).ok());
            match current {
                Some(c) if c.describes(sym) => continue,
                Some(_) => counts.updated += 1,
                None => counts.added += 1,
            }
            table.insert(
                sid.clone(),
                serde_json::to_value(JudgedSymbol::from_symbol(sym, now))?,
            );
        }
        let before = table.len();
        table.retain(|sid, _| ids.contains(sid));
        counts.removed = before - table.len();
        Ok((counts, table))
    })();
    let (counts, table) = match staged {
        Ok(s) => s,
        Err(e) => {
            let _ = repo.discard_speculation(spec);
            return Err(e);
        }
    };
    if counts == RefreshCounts::default() {
        let _ = repo.discard_speculation(spec);
        return Ok(counts);
    }
    let staged = repo
        .spec_set_json(spec, &judged_symbols_root(), &Value::Object(table))
        .map_err(|e| AsdError::Other(e.to_string()));
    if let Err(e) = staged {
        let _ = repo.discard_speculation(spec);
        return Err(e);
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new(
            "asd",
            IntentCategory::Refine,
            format!(
                "judged symbols: {} added, {} updated, {} removed",
                counts.added, counts.updated, counts.removed
            ),
        ),
    )
    .map_err(|e| AsdError::Other(e.to_string()))?;
    Ok(counts)
}

/// [`refresh`] against the local ref's own index (the `by-qname` tree).
pub fn refresh_from_index(repo: &Repository, local_ref: &str) -> Result<RefreshCounts> {
    let id_map: HashMap<String, Symbol> = tree(repo, local_ref, "/asd/v1/index/by-qname")
        .into_values()
        .filter_map(|v| serde_json::from_value::<Symbol>(v).ok())
        .map(|s| (s.symbol_id.clone(), s))
        .collect();
    refresh(repo, &id_map)
}

/// Resolves the symbol ids judgment is filed under against this machine's
/// index: directly, or (an id the index doesn't hold) by the qname the table
/// records for it.
pub struct Resolver<'a> {
    id_map: &'a HashMap<String, Symbol>,
    table: BTreeMap<String, JudgedSymbol>,
    by_qname: HashMap<&'a str, &'a Symbol>,
}

impl<'a> Resolver<'a> {
    /// A resolver over `id_map` (symbol id → symbol, the local index) and
    /// the table on `judgment_ref`.
    pub fn new(repo: &Repository, judgment_ref: &str, id_map: &'a HashMap<String, Symbol>) -> Self {
        Self {
            id_map,
            table: read_table(repo, judgment_ref),
            by_qname: id_map.values().map(|s| (s.qname.as_str(), s)).collect(),
        }
    }

    /// The local symbol judgment filed under `symbol_id` is about.
    pub fn resolve(&self, symbol_id: &str) -> Option<&'a Symbol> {
        if let Some(s) = self.id_map.get(symbol_id) {
            return Some(s);
        }
        let judged = self.table.get(symbol_id)?;
        self.by_qname.get(judged.qname.as_str()).copied()
    }

    /// The other ids judgment about `symbol` is filed under: ids the local
    /// index doesn't hold whose recorded qname is `symbol`'s.
    pub fn aliases(&self, symbol: &Symbol) -> Vec<String> {
        self.table
            .values()
            .filter(|j| {
                j.qname == symbol.qname
                    && j.symbol_id != symbol.symbol_id
                    && !self.id_map.contains_key(&j.symbol_id)
            })
            .map(|j| j.symbol_id.clone())
            .collect()
    }

    /// What the table records about `symbol_id`.
    pub fn judged(&self, symbol_id: &str) -> Option<&JudgedSymbol> {
        self.table.get(symbol_id)
    }
}

/// The ids judgment about `symbol` is filed under besides its own (see
/// [`Resolver::aliases`]), read without building the whole local id map:
/// each candidate is checked against the local `by-qname` index.
pub fn aliases_of(
    repo: &Repository,
    local_ref: &str,
    judgment_ref: &str,
    symbol: &Symbol,
) -> Vec<String> {
    if judgment_ref == local_ref {
        return Vec::new();
    }
    read_table(repo, judgment_ref)
        .into_values()
        .filter(|j| j.qname == symbol.qname && j.symbol_id != symbol.symbol_id)
        .filter(|j| {
            // An id the local index still holds is its own symbol.
            !matches!(
                repo.get_json(local_ref, &paths::qname_index_path(&j.qname)),
                Ok(v) if v.get("symbol_id").and_then(Value::as_str) == Some(j.symbol_id.as_str())
            )
        })
        .map(|j| j.symbol_id)
        .collect()
}
