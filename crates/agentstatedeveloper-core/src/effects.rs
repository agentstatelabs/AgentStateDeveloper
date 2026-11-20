use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::IntentCategory;

use crate::engine::Engine;
use crate::error::{AsdError, Result};
use crate::paths;
use crate::schema::{
    Effect, EffectDecl, Mismatch, RuntimeEvidence, Verification, VerificationSource,
    VerificationStatus,
};
use crate::search_fts::SearchFtsDb;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub trait EffectStore {
    fn get_effects(&self, ref_name: &str, symbol_id: &str) -> Result<Option<EffectDecl>>;
    fn put_effects(
        &self,
        ref_name: &str,
        symbol_id: &str,
        decl: &EffectDecl,
        agent_id: &str,
    ) -> Result<()>;
}

pub struct AsgEffectStore<'a> {
    pub repo: &'a Repository,
    /// Borrowed FTS connection from the owning `Engine`.  When `Some`,
    /// enables the SQLite write-through cache without a per-call
    /// `Connection::open`.
    pub fts: Option<&'a SearchFtsDb>,
}

impl<'a> AsgEffectStore<'a> {
    pub fn new(repo: &'a Repository) -> Self {
        Self { repo, fts: None }
    }
    /// Convenience: borrow the FTS connection already open in `engine`.
    pub fn from_engine(engine: &'a Engine) -> Self {
        Self {
            repo: &engine.repo,
            // The judgment caches only while they mirror the judgment ref.
            fts: engine.judgment_cache(),
        }
    }
}

/// List every stored `EffectDecl` in the workspace as `(symbol_id, decl)`
/// pairs by walking the `/asd/v1/effects` subtree. Read-only. Used by
/// overview-style consumers (e.g. `asd-serve`'s `/api/v1/effects/overview`)
/// that need the whole distribution rather than one symbol's decl — the
/// per-symbol path stays `EffectStore::get_effects`.
pub fn list_all_effect_decls(
    repo: &Repository,
    ref_name: &str,
) -> Result<Vec<(String, EffectDecl)>> {
    let prefix = format!("{}/effects", paths::ASD_ROOT);
    let mut out: Vec<(String, EffectDecl)> = Vec::new();
    if let Ok(serde_json::Value::Object(map)) = repo.get_tree(ref_name, &prefix) {
        for (symbol_id, value) in map {
            if let Ok(decl) = serde_json::from_value::<EffectDecl>(value) {
                out.push((symbol_id, decl));
            }
        }
    }
    // A split store lays its judgment over the local records, and has
    // judgment for symbols this machine hasn't indexed.
    let judgment_ref = crate::layout::judgment_ref(repo, ref_name);
    if judgment_ref != ref_name {
        let mut judgment = all_effect_judgment(repo, judgment_ref);
        for (sid, decl) in out.iter_mut() {
            if let Some(j) = judgment.remove(sid.as_str())
                && let Some(merged) = overlay(sid, Some(decl.clone()), &j)
            {
                *decl = merged;
            }
        }
        for (sid, j) in judgment {
            if let Some(decl) = overlay(&sid, None, &j) {
                out.push((sid, decl));
            }
        }
    }
    Ok(out)
}

/// What a re-index stores for a symbol, given what is stored for it now and
/// what its adapter inferred this run (`inferred` stamped with
/// [`Effect::adapter`]).
///
/// The index owns inferred effects and the static verification of them —
/// nothing anyone else recorded:
/// - A declaration made by hand (`effect_declare`; its effects carry no
///   `adapter`) stands. This run's inference is recorded against it as
///   verification mismatches, the same ones `verify-effects` reports.
/// - Otherwise `declared` becomes this run's inference.
/// - A static verification is replaced when its verdict changed — an
///   unchanged one keeps its time, so a re-index leaves an unchanged symbol's
///   record as it was. A runtime or test verification is evidence the index
///   cannot reproduce, and is kept. So are runtime confidence,
///   `confidence`, the matched policy, and the transitive effects (which the
///   transitive pass recomputes).
///
/// Effects inferred before inference was stamped carry no `adapter` either. A
/// list identical to this run's inference is taken as inferred; any other is
/// kept as declared — a stale inference then shows up as a mismatch rather
/// than a declaration being dropped.
pub fn merge_reindexed_effects(
    existing: Option<EffectDecl>,
    symbol_id: &str,
    inferred: Vec<Effect>,
    file: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> EffectDecl {
    let mut decl = existing.unwrap_or_else(|| EffectDecl {
        symbol_id: symbol_id.to_string(),
        declared: Vec::new(),
        transitive: Vec::new(),
        verification: None,
        confidence: None,
        runtime: None,
        matched_policy: None,
    });
    decl.symbol_id = symbol_id.to_string();

    let declared_by_hand = decl.declared.iter().any(|e| e.adapter.is_none())
        && !same_effects(&decl.declared, &inferred);

    let (status, mismatches) = if declared_by_hand {
        let mismatches = static_mismatches(&decl.declared, &inferred, file);
        let status = if mismatches.is_empty() {
            VerificationStatus::Ok
        } else {
            VerificationStatus::Mismatch
        };
        (status, mismatches)
    } else {
        // An empty inference means the adapter could not determine effects,
        // not that it confirmed purity — Unverified until a trace or a
        // declaration says more.
        let status = if inferred.is_empty() {
            VerificationStatus::Unverified
        } else {
            VerificationStatus::Ok
        };
        decl.declared = inferred;
        (status, Vec::new())
    };

    let fresh = Verification {
        by: VerificationSource::StaticChecker,
        at: now,
        status,
        mismatches,
    };
    match &decl.verification {
        None => decl.verification = Some(fresh),
        Some(v) if matches!(v.by, VerificationSource::StaticChecker) => {
            let verdict = |v: &Verification| serde_json::to_value((&v.status, &v.mismatches)).ok();
            if verdict(v) != verdict(&fresh) {
                decl.verification = Some(fresh);
            }
        }
        Some(_) => {}
    }
    decl
}

/// Whether an effects record holds what no re-index can reproduce: runtime
/// evidence, or a verification by a trace or a test. Such a record is kept
/// when its symbol leaves the index; anything else is re-derived from source.
pub fn carries_evidence(decl: &EffectDecl) -> bool {
    decl.runtime.is_some()
        || decl
            .verification
            .as_ref()
            .is_some_and(|v| !matches!(v.by, VerificationSource::StaticChecker))
}

/// [`carries_evidence`] for a stored record; one that does not parse holds
/// nothing worth keeping.
pub(crate) fn value_carries_evidence(value: &serde_json::Value) -> bool {
    serde_json::from_value::<EffectDecl>(value.clone()).is_ok_and(|decl| carries_evidence(&decl))
}

/// Same effects in any order, ignoring the provenance stamp and the
/// `verify-effects` flag.
fn same_effects(a: &[Effect], b: &[Effect]) -> bool {
    let key = |e: &Effect| {
        (
            e.effect.clone(),
            e.qualifiers.to_string(),
            e.note.clone(),
            e.source_pattern.clone(),
        )
    };
    let mut a: Vec<_> = a.iter().map(key).collect();
    let mut b: Vec<_> = b.iter().map(key).collect();
    a.sort();
    b.sort();
    a == b
}

/// Declared-vs-inferred mismatches by category, as `verify-effects` reports
/// them.
fn static_mismatches(declared: &[Effect], inferred: &[Effect], file: &str) -> Vec<Mismatch> {
    let mut mismatches = Vec::new();
    for d in declared {
        if !inferred.iter().any(|i| i.effect == d.effect) {
            mismatches.push(Mismatch {
                kind: "declared_not_inferred".to_string(),
                effect: d.effect.clone(),
                detected_in: Some(file.to_string()),
                note: Some("declared but not found by static checker".to_string()),
            });
        }
    }
    for i in inferred {
        if !declared.iter().any(|d| d.effect == i.effect) {
            mismatches.push(Mismatch {
                kind: "inferred_not_declared".to_string(),
                effect: i.effect.clone(),
                detected_in: Some(file.to_string()),
                note: Some("found by static checker but not in declared effects".to_string()),
            });
        }
    }
    mismatches
}

// ---------------------------------------------------------------------------
// Judgment in an effects record (DESIGN.md Plan W t-003)
// ---------------------------------------------------------------------------

/// The effects declared for a symbol by hand (`effect_declare`): the
/// judgment part of an effects record that says what the symbol does. On the
/// judgment ref at `effects-declared/<symbol_id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclaredEffects {
    pub symbol_id: String,
    pub declared: Vec<Effect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_policy: Option<String>,
    /// When it was declared. `UNIX_EPOCH` for a declaration taken from a
    /// record written before Plan W, which carries no time.
    pub at: DateTime<Utc>,
}

/// Evidence about a symbol's effects no re-index can reproduce: runtime-trace
/// counts, and a verification by a trace or a test. On the judgment ref at
/// `evidence/<symbol_id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectEvidence {
    pub symbol_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeEvidence>,
    /// Only a runtime or test verification; a static one is the index's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// The latest observation or verification it holds.
    pub at: DateTime<Utc>,
}

/// The judgment in one effects record.
#[derive(Debug, Clone, Default)]
pub struct EffectJudgment {
    pub declared: Option<DeclaredEffects>,
    pub evidence: Option<EffectEvidence>,
}

/// How an effects record's effects without an `adapter` stamp are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// Written by this build, which stamps every inferred effect: every
    /// unstamped effect is a declaration.
    Stamped,
    /// Written by an older build, perhaps before inference was stamped
    /// (1.4.1). An unstamped list whose last static check found nothing to
    /// report is that check's own inference; any other is a declaration,
    /// as [`merge_reindexed_effects`] reads it.
    Legacy,
}

fn not_static(v: &Verification) -> bool {
    !matches!(v.by, VerificationSource::StaticChecker)
}

/// The judgment in `decl`. See [`Provenance`] for which effects count as
/// declared; `declared_at` stamps a declaration.
pub fn judgment_of(
    decl: &EffectDecl,
    provenance: Provenance,
    declared_at: DateTime<Utc>,
) -> EffectJudgment {
    let by_hand: Vec<Effect> = decl
        .declared
        .iter()
        .filter(|e| e.adapter.is_none())
        .cloned()
        .collect();
    let looks_inferred = provenance == Provenance::Legacy
        && by_hand.len() == decl.declared.len()
        && decl.verification.as_ref().is_some_and(|v| {
            !not_static(v)
                && v.mismatches.is_empty()
                && matches!(
                    v.status,
                    VerificationStatus::Ok | VerificationStatus::Unverified
                )
        });
    let declared = (!by_hand.is_empty() && !looks_inferred).then(|| DeclaredEffects {
        symbol_id: decl.symbol_id.clone(),
        declared: by_hand,
        matched_policy: decl.matched_policy.clone(),
        at: declared_at,
    });

    let verification = decl.verification.clone().filter(not_static);
    let evidence = (decl.runtime.is_some() || verification.is_some()).then(|| {
        let at = [
            decl.runtime.as_ref().map(|r| r.last_observed_at),
            verification.as_ref().map(|v| v.at),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
        EffectEvidence {
            symbol_id: decl.symbol_id.clone(),
            runtime: decl.runtime.clone(),
            verification,
            confidence: decl.confidence,
            at,
        }
    });
    EffectJudgment { declared, evidence }
}

/// The record reads see: the local record (inference, the static check, and
/// whatever this machine last wrote) with the judgment laid over it. A
/// declaration stands in for inference, as [`merge_reindexed_effects`]
/// keeps it; evidence replaces the record's runtime counts, confidence, and
/// any verification that isn't a newer runtime or test one.
pub fn overlay(
    symbol_id: &str,
    local: Option<EffectDecl>,
    judgment: &EffectJudgment,
) -> Option<EffectDecl> {
    if local.is_none() && judgment.declared.is_none() && judgment.evidence.is_none() {
        return None;
    }
    let mut decl = local.unwrap_or_else(|| EffectDecl {
        symbol_id: symbol_id.to_string(),
        declared: Vec::new(),
        transitive: Vec::new(),
        verification: None,
        confidence: None,
        runtime: None,
        matched_policy: None,
    });
    if let Some(d) = &judgment.declared {
        decl.declared = d.declared.clone();
        decl.matched_policy = d.matched_policy.clone();
    }
    if let Some(ev) = &judgment.evidence {
        decl.runtime = ev.runtime.clone();
        decl.confidence = ev.confidence.or(decl.confidence);
        if let Some(v) = &ev.verification {
            let keep_local = decl
                .verification
                .as_ref()
                .is_some_and(|l| not_static(l) && l.at > v.at);
            if !keep_local {
                decl.verification = Some(v.clone());
            }
        }
    }
    Some(decl)
}

/// Whether two judgment records hold the same thing, ignoring `at`.
pub(crate) fn same_judgment(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    let strip = |v: &serde_json::Value| {
        let mut v = v.clone();
        if let Some(m) = v.as_object_mut() {
            m.remove("at");
        }
        v
    };
    strip(a) == strip(b)
}

/// The judgment stored for `symbol_id` on `judgment_ref`.
fn read_judgment(repo: &Repository, judgment_ref: &str, symbol_id: &str) -> EffectJudgment {
    let read = |path: String| repo.get_json(judgment_ref, &path).ok();
    EffectJudgment {
        declared: read(paths::effects_declared_path(symbol_id))
            .and_then(|v| serde_json::from_value(v).ok()),
        evidence: read(paths::effect_evidence_path(symbol_id))
            .and_then(|v| serde_json::from_value(v).ok()),
    }
}

impl<'a> EffectStore for AsgEffectStore<'a> {
    fn get_effects(&self, ref_name: &str, symbol_id: &str) -> Result<Option<EffectDecl>> {
        // Fast path: SQLite cache, which holds what reads see (the judgment
        // laid over the local record).
        let cache_key = crate::caches::key(self.repo, ref_name);
        if let Some(fts) = self.fts {
            if fts.effects_cached_for(symbol_id, &cache_key) {
                if let Ok(opt) = fts.get_effects_for(symbol_id, &cache_key) {
                    return Ok(opt);
                }
            }
        }

        // Authoritative git path + populate cache as side effect.
        let path = paths::effects_path(symbol_id);
        let local = match self.repo.get_json(ref_name, &path) {
            Ok(value) => Some(serde_json::from_value::<EffectDecl>(value)?),
            Err(agentstategraph::RepoError::Tree(_)) => None,
            Err(e) => return Err(AsdError::Repo(e)),
        };
        let judgment_ref = crate::layout::judgment_ref(self.repo, ref_name);
        let result = if judgment_ref == ref_name {
            local
        } else {
            overlay(
                symbol_id,
                local,
                &read_judgment(self.repo, judgment_ref, symbol_id),
            )
        };
        if let Some(ref decl) = result {
            if let Some(fts) = self.fts {
                let _ = fts.upsert_effects(symbol_id, &cache_key, decl);
            }
        }
        Ok(result)
    }

    /// Writes the whole record to the local ref, as before (older binaries
    /// read it there), and the judgment in it to the judgment ref when that
    /// changed: a declaration, or runtime or test evidence.
    fn put_effects(
        &self,
        ref_name: &str,
        symbol_id: &str,
        decl: &EffectDecl,
        agent_id: &str,
    ) -> Result<()> {
        // Git is authoritative — always write there first.
        let path = paths::effects_path(symbol_id);
        let value = serde_json::to_value(decl)?;
        let opts = CommitOptions::new(
            agent_id,
            IntentCategory::Refine,
            format!("declare effects for {}", symbol_id),
        );
        self.repo.set_json(ref_name, &path, &value, opts)?;

        let judgment_ref = crate::layout::judgment_ref(self.repo, ref_name);
        if judgment_ref != ref_name {
            let now = Utc::now();
            let stored = read_judgment(self.repo, judgment_ref, symbol_id);
            let mut fresh = judgment_of(decl, Provenance::Stamped, now);
            // An unchanged declaration keeps the time it was made.
            if let (Some(f), Some(s)) = (&mut fresh.declared, &stored.declared)
                && same_judgment(&serde_json::to_value(&*f)?, &serde_json::to_value(s)?)
            {
                f.at = s.at;
            }
            let spec = self
                .repo
                .speculate(judgment_ref, Some("asd-effects-judgment".into()))?;
            let staged = (|| -> Result<bool> {
                let mut changed = false;
                for (path, new, old) in [
                    (
                        paths::effects_declared_path(symbol_id),
                        fresh
                            .declared
                            .as_ref()
                            .map(serde_json::to_value)
                            .transpose()?,
                        stored
                            .declared
                            .as_ref()
                            .map(serde_json::to_value)
                            .transpose()?,
                    ),
                    (
                        paths::effect_evidence_path(symbol_id),
                        fresh
                            .evidence
                            .as_ref()
                            .map(serde_json::to_value)
                            .transpose()?,
                        stored
                            .evidence
                            .as_ref()
                            .map(serde_json::to_value)
                            .transpose()?,
                    ),
                ] {
                    match (new, old) {
                        (Some(n), Some(o)) if n == o => {}
                        (Some(n), _) => {
                            self.repo.spec_set_json(spec, &path, &n)?;
                            changed = true;
                        }
                        (None, Some(_)) => {
                            self.repo.spec_delete(spec, &path)?;
                            changed = true;
                        }
                        (None, None) => {}
                    }
                }
                Ok(changed)
            })();
            match staged {
                Ok(true) => {
                    self.repo.commit_speculation(
                        spec,
                        CommitOptions::new(
                            agent_id,
                            IntentCategory::Refine,
                            format!("effects judgment for {symbol_id}"),
                        ),
                    )?;
                }
                Ok(false) => {
                    let _ = self.repo.discard_speculation(spec);
                }
                Err(e) => {
                    let _ = self.repo.discard_speculation(spec);
                    return Err(e);
                }
            }
        }

        // Best-effort SQLite write-through of what reads now see.
        if let Some(fts) = self.fts {
            let seen = if judgment_ref == ref_name {
                Some(decl.clone())
            } else {
                overlay(
                    symbol_id,
                    Some(decl.clone()),
                    &read_judgment(self.repo, judgment_ref, symbol_id),
                )
            };
            if let Some(seen) = seen {
                let _ =
                    fts.upsert_effects(symbol_id, &crate::caches::key(self.repo, ref_name), &seen);
            }
        }
        Ok(())
    }
}

/// Every symbol's judgment on `judgment_ref`, by symbol id.
pub fn all_effect_judgment(
    repo: &Repository,
    judgment_ref: &str,
) -> std::collections::HashMap<String, EffectJudgment> {
    let mut out: std::collections::HashMap<String, EffectJudgment> = Default::default();
    let tree = |dir: &str| match repo.get_tree(judgment_ref, &format!("{}/{dir}", paths::ASD_ROOT))
    {
        Ok(serde_json::Value::Object(m)) => m,
        _ => Default::default(),
    };
    for (sid, v) in tree("effects-declared") {
        if let Ok(d) = serde_json::from_value(v) {
            out.entry(sid).or_default().declared = Some(d);
        }
    }
    for (sid, v) in tree("evidence") {
        if let Ok(e) = serde_json::from_value(v) {
            out.entry(sid).or_default().evidence = Some(e);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{EffectCategory, RuntimeEvidence, TransitiveEffect};
    use chrono::Utc;

    fn inferred(category: EffectCategory) -> Effect {
        Effect {
            adapter: Some("python".into()),
            ..Effect::new(category)
        }
    }

    fn by_hand(category: EffectCategory, note: &str) -> Effect {
        Effect {
            note: Some(note.into()),
            ..Effect::new(category)
        }
    }

    fn decl(declared: Vec<Effect>) -> EffectDecl {
        EffectDecl {
            symbol_id: "sym".into(),
            declared,
            transitive: Vec::new(),
            verification: None,
            confidence: None,
            runtime: None,
            matched_policy: None,
        }
    }

    /// `Effect` has no `PartialEq`; compare what is stored.
    fn json(effects: &[Effect]) -> serde_json::Value {
        serde_json::to_value(effects).unwrap()
    }

    fn kinds(d: &EffectDecl) -> Vec<(String, String)> {
        let v = d.verification.as_ref().expect("verification");
        v.mismatches
            .iter()
            .map(|m| (m.kind.clone(), m.effect.as_str().to_string()))
            .collect()
    }

    #[test]
    fn a_new_symbol_gets_its_inferred_effects() {
        let d = merge_reindexed_effects(
            None,
            "sym",
            vec![inferred(EffectCategory::IoNetOut)],
            "a.py",
            Utc::now(),
        );
        assert_eq!(
            json(&d.declared),
            json(&[inferred(EffectCategory::IoNetOut)])
        );
        let v = d.verification.unwrap();
        assert!(matches!(v.by, VerificationSource::StaticChecker));
        assert!(matches!(v.status, VerificationStatus::Ok));

        let none = merge_reindexed_effects(None, "sym", Vec::new(), "a.py", Utc::now());
        assert!(matches!(
            none.verification.unwrap().status,
            VerificationStatus::Unverified
        ));
    }

    #[test]
    fn a_hand_declaration_survives_and_is_checked_against_the_inference() {
        let declared = vec![by_hand(EffectCategory::IoNetOut, "calls the rates API")];
        let d = merge_reindexed_effects(
            Some(decl(declared.clone())),
            "sym",
            vec![inferred(EffectCategory::IoFsRead)],
            "a.py",
            Utc::now(),
        );
        assert_eq!(json(&d.declared), json(&declared));
        assert!(matches!(
            d.verification.as_ref().unwrap().status,
            VerificationStatus::Mismatch
        ));
        assert_eq!(
            kinds(&d),
            vec![
                ("declared_not_inferred".into(), "io.net.out".into()),
                ("inferred_not_declared".into(), "io.fs.read".into()),
            ]
        );
    }

    #[test]
    fn a_previous_inference_is_replaced() {
        let d = merge_reindexed_effects(
            Some(decl(vec![inferred(EffectCategory::IoNetOut)])),
            "sym",
            vec![inferred(EffectCategory::IoFsRead)],
            "a.py",
            Utc::now(),
        );
        assert_eq!(
            json(&d.declared),
            json(&[inferred(EffectCategory::IoFsRead)])
        );
        assert!(kinds(&d).is_empty());
    }

    #[test]
    fn an_unstamped_list_equal_to_the_inference_is_taken_as_inferred() {
        // Stored before inferred effects were stamped with their adapter.
        let legacy = Effect::new(EffectCategory::IoNetOut);
        let first = merge_reindexed_effects(
            Some(decl(vec![legacy])),
            "sym",
            vec![inferred(EffectCategory::IoNetOut)],
            "a.py",
            Utc::now(),
        );
        assert_eq!(
            json(&first.declared),
            json(&[inferred(EffectCategory::IoNetOut)])
        );

        // Now stamped, so the next change to the code replaces it.
        let next = merge_reindexed_effects(
            Some(first),
            "sym",
            vec![inferred(EffectCategory::IoFsWrite)],
            "a.py",
            Utc::now(),
        );
        assert_eq!(
            json(&next.declared),
            json(&[inferred(EffectCategory::IoFsWrite)])
        );
    }

    #[test]
    fn runtime_evidence_confidence_policy_and_transitive_are_kept() {
        let traced = Verification {
            by: VerificationSource::RuntimeTracer,
            at: Utc::now(),
            status: VerificationStatus::Ok,
            mismatches: Vec::new(),
        };
        let runtime = RuntimeEvidence {
            confirmations: 3,
            contradictions: 0,
            prior: 0.5,
            last_trace_id: Some("trace-1".into()),
            last_observed_at: Utc::now(),
        };
        let mut existing = decl(vec![inferred(EffectCategory::IoNetOut)]);
        existing.verification = Some(traced.clone());
        existing.confidence = Some(0.9);
        existing.runtime = Some(runtime);
        existing.matched_policy = Some("net-ok".into());
        existing.transitive = vec![TransitiveEffect {
            effect: EffectCategory::IoFsRead,
            via: vec!["callee".into()],
            qualifiers: serde_json::Value::Null,
        }];

        let d = merge_reindexed_effects(
            Some(existing.clone()),
            "sym",
            vec![inferred(EffectCategory::IoNetOut)],
            "a.py",
            Utc::now(),
        );
        let v = d.verification.unwrap();
        assert!(matches!(v.by, VerificationSource::RuntimeTracer));
        assert_eq!(v.at, traced.at);
        assert_eq!(d.confidence, Some(0.9));
        assert_eq!(d.runtime.unwrap().confirmations, 3);
        assert_eq!(d.matched_policy.as_deref(), Some("net-ok"));
        assert_eq!(d.transitive.len(), 1);
    }

    #[test]
    fn a_static_verification_is_restamped_only_when_its_verdict_changes() {
        let then = Utc::now() - chrono::Duration::hours(1);
        let mut existing = decl(vec![inferred(EffectCategory::IoNetOut)]);
        existing.verification = Some(Verification {
            by: VerificationSource::StaticChecker,
            at: then,
            status: VerificationStatus::Ok,
            mismatches: Vec::new(),
        });
        let now = Utc::now();
        let same = merge_reindexed_effects(
            Some(existing.clone()),
            "sym",
            vec![inferred(EffectCategory::IoNetOut)],
            "a.py",
            now,
        );
        assert_eq!(
            serde_json::to_value(&same).unwrap(),
            serde_json::to_value(&existing).unwrap(),
            "an unchanged symbol's record must come back byte-identical"
        );

        let changed = merge_reindexed_effects(Some(existing), "sym", Vec::new(), "a.py", now);
        let v = changed.verification.unwrap();
        assert_eq!(v.at, now);
        assert!(matches!(v.status, VerificationStatus::Unverified));
    }

    // ---- Plan W t-003: the judgment in a record ----------------------------

    fn checked(status: VerificationStatus, mismatches: usize) -> Verification {
        Verification {
            by: VerificationSource::StaticChecker,
            at: Utc::now(),
            status,
            mismatches: (0..mismatches)
                .map(|_| Mismatch {
                    kind: "declared_not_inferred".into(),
                    effect: EffectCategory::IoNetOut,
                    detected_in: None,
                    note: None,
                })
                .collect(),
        }
    }

    #[test]
    fn this_build_reads_every_unstamped_effect_as_declared() {
        let mut d = decl(vec![
            inferred(EffectCategory::IoFsRead),
            by_hand(EffectCategory::IoNetOut, "calls the API"),
        ]);
        d.verification = Some(checked(VerificationStatus::Ok, 0));
        let j = judgment_of(&d, Provenance::Stamped, Utc::now());
        let declared = j.declared.unwrap();
        assert_eq!(
            json(&declared.declared),
            json(&[by_hand(EffectCategory::IoNetOut, "calls the API")])
        );
        assert!(j.evidence.is_none(), "a static check is the index's");
    }

    #[test]
    fn an_older_record_whose_check_found_nothing_is_inference() {
        let mut d = decl(vec![Effect::new(EffectCategory::IoFsRead)]);
        d.verification = Some(checked(VerificationStatus::Ok, 0));
        assert!(
            judgment_of(&d, Provenance::Legacy, Utc::now())
                .declared
                .is_none()
        );
        // Mismatches mean the index disagreed with it: a declaration.
        d.verification = Some(checked(VerificationStatus::Mismatch, 1));
        assert!(
            judgment_of(&d, Provenance::Legacy, Utc::now())
                .declared
                .is_some()
        );
        // Never checked: kept as declared, as a re-index would keep it.
        d.verification = None;
        assert!(
            judgment_of(&d, Provenance::Legacy, Utc::now())
                .declared
                .is_some()
        );
    }

    #[test]
    fn evidence_carries_runtime_counts_and_a_trace_verification() {
        let mut d = decl(vec![inferred(EffectCategory::IoFsRead)]);
        d.runtime = Some(RuntimeEvidence {
            confirmations: 2,
            contradictions: 1,
            prior: 0.5,
            last_trace_id: None,
            last_observed_at: Utc::now(),
        });
        d.confidence = Some(0.6);
        let j = judgment_of(&d, Provenance::Legacy, Utc::now());
        let ev = j.evidence.unwrap();
        assert_eq!(ev.runtime.unwrap().confirmations, 2);
        assert_eq!(ev.confidence, Some(0.6));
        assert!(j.declared.is_none());
    }

    #[test]
    fn overlay_puts_a_declaration_in_place_of_inference() {
        let local = decl(vec![inferred(EffectCategory::IoFsRead)]);
        let j = EffectJudgment {
            declared: Some(DeclaredEffects {
                symbol_id: "sym".into(),
                declared: vec![by_hand(EffectCategory::IoNetOut, "x")],
                matched_policy: Some("p".into()),
                at: Utc::now(),
            }),
            evidence: None,
        };
        let seen = overlay("sym", Some(local), &j).unwrap();
        assert_eq!(
            json(&seen.declared),
            json(&[by_hand(EffectCategory::IoNetOut, "x")])
        );
        assert_eq!(seen.matched_policy.as_deref(), Some("p"));
        assert!(overlay("sym", None, &EffectJudgment::default()).is_none());
    }
}
