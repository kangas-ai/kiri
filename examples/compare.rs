//! Offline reducer for matched, externally timed test runs. See docs/performance.md.
use anyhow::{bail, ensure, Context, Result};
use cargo_kiri::Blob;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Arm {
    Cargo,
    KiriLocal,
    Reclient,
    KiriShared,
}
use Arm::*;
const ARMS: [Arm; 4] = [Cargo, KiriLocal, Reclient, KiriShared];

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum TargetState {
    Empty,
    Retained,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Case {
    workload: String,
    toolchain: String,
    revision: String,
    target_state: TargetState,
    harnesses: u32,
    tests: u32,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Coverage {
    inventory: Blob,
    test_results: Blob,
    launched: u32,
    test_count: u32,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Pass,
    Miss,
    Failed,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Cache {
    ReaderCacheMiss {},
    Actions {
        hits: u32,
        misses: u32,
        remote_executions: u32,
    },
    Hit(Hit),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hit {
    role: String,
    compiles: u64,
    probes: u64,
    unit_reads: u64,
    payload_objects: u64,
    manifest_bytes: u64,
    payload_bytes: u64,
    requested_bytes: u64,
    storage: Storage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Storage {
    lookup_attempts: u64,
    read_attempts: u64,
    cas_download_bytes: u64,
    cas_upload_bytes: u64,
    rpcs: u64,
    write_attempts: Option<u64>,
    ac_updates: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    trial: u32,
    arm: Arm,
    case: Case,
    setup_ms: u32,
    producer_ms: u32,
    wall_ms: u32,
    verdict: Verdict,
    coverage: Option<Coverage>,
    cache: Option<Cache>,
}

impl Row {
    fn validate(&self) -> Result<()> {
        let seed_failed =
            self.verdict == Verdict::Failed && self.producer_ms > 0 && self.cache.is_none();
        ensure!(
            self.setup_ms <= self.wall_ms && (self.wall_ms > 0 || seed_failed),
            "invalid consumer wall/setup"
        );
        if self.arm == Cargo && self.case.target_state == TargetState::Empty {
            ensure!(self.producer_ms == 0, "empty-target Cargo has no seed");
        }
        if self.case.target_state == TargetState::Retained && self.verdict == Verdict::Pass {
            ensure!(
                self.producer_ms > 0,
                "missing retained-target preparation cost"
            );
        }
        if self.verdict == Verdict::Pass {
            let c = self
                .coverage
                .as_ref()
                .context("missing fresh test evidence")?;
            ensure!(
                c.launched == self.case.harnesses && c.test_count == self.case.tests,
                "incomplete fresh test coverage"
            );
            for blob in [&c.inventory, &c.test_results] {
                blob.validate()?;
                ensure!(blob.size > 2, "empty proof inventory/results");
            }
        } else {
            ensure!(
                self.coverage.is_none(),
                "do not submit partial coverage as complete"
            );
        }
        if self.verdict == Verdict::Miss {
            ensure!(
                matches!(self.cache, Some(Cache::ReaderCacheMiss {})),
                "not a terminal reader miss"
            );
        }
        match (&self.cache, self.arm) {
            (None, Cargo) => (),
            (None, _) if self.verdict == Verdict::Failed => (),
            (Some(Cache::ReaderCacheMiss {}), KiriLocal | KiriShared) => (),
            (
                Some(Cache::Actions {
                    hits,
                    misses,
                    remote_executions,
                }),
                Reclient,
            ) => {
                ensure!(*remote_executions == 0, "not storage-only reclient");
                ensure!(
                    *hits == 0 || self.producer_ms > 0,
                    "unaccounted action cache seed"
                );
                ensure!(
                    *hits > 0
                        || *misses > 0
                        || self.case.target_state == TargetState::Retained
                        || self.verdict == Verdict::Failed,
                    "no reclient actions on an empty-target run"
                );
            }
            (Some(Cache::Hit(h)), KiriLocal | KiriShared) => {
                let s = &h.storage;
                ensure!(
                    self.producer_ms > 0
                        && h.role == "reader"
                        && h.compiles == 0
                        && h.probes == 0
                        && h.unit_reads == 0,
                    "not a seeded, compile-free reader hit"
                );
                ensure!(
                    h.payload_objects > 0
                        && h.manifest_bytes > 0
                        && h.payload_bytes > 0
                        && h.payload_bytes == h.requested_bytes
                        && s.lookup_attempts == 1
                        && h.payload_objects.checked_add(1) == Some(s.read_attempts)
                        && h.manifest_bytes.checked_add(h.requested_bytes)
                            == Some(s.cas_download_bytes)
                        && s.cas_upload_bytes == 0,
                    "not a final payload restore"
                );
                let read_only = if self.arm == KiriShared {
                    s.rpcs > 0 && s.write_attempts == Some(0) && s.ac_updates == Some(0)
                } else {
                    s.rpcs == 0
                        && s.write_attempts.unwrap_or(0) == 0
                        && s.ac_updates.unwrap_or(0) == 0
                };
                ensure!(read_only, "wrong backend or reader write");
            }
            _ => bail!("cache evidence does not belong to this arm"),
        }
        Ok(())
    }

    fn seeded_ms(&self) -> u64 {
        u64::from(self.producer_ms) + u64::from(self.wall_ms)
    }
}

fn distribution(values: impl Iterator<Item = f64>) -> Value {
    let mut v: Vec<_> = values.collect();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        return json!({"n":0});
    }
    json!({"n":n,"min":v[0],"median":(v[(n-1)/2]+v[n/2])/2.,"max":v[n-1]})
}

fn compare(rows: &[Row]) -> Result<Value> {
    let case = &rows.first().context("empty study")?.case;
    for (id, lengths) in [
        (&case.workload, &[64][..]),
        (&case.toolchain, &[64][..]),
        (&case.revision, &[40, 64][..]),
    ] {
        ensure!(
            lengths.contains(&id.len())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "invalid case identity"
        );
    }
    ensure!(
        case.tests > 0 && case.harnesses > 0,
        "missing Cargo discovery"
    );
    let mut blocks = BTreeMap::<u32, BTreeMap<Arm, &Row>>::new();
    let mut reference = None;
    for row in rows {
        ensure!(
            &row.case == case,
            "different workload, toolchain, revision, target state or test plan"
        );
        row.validate()
            .with_context(|| format!("trial {}", row.trial))?;
        if let Some(c) = &row.coverage {
            ensure!(
                *reference.get_or_insert(c) == c,
                "different artifact inventory or test results"
            );
        }
        ensure!(
            blocks
                .entry(row.trial)
                .or_default()
                .insert(row.arm, row)
                .is_none(),
            "duplicate trial/arm"
        );
    }
    ensure!(
        blocks.values().all(|b| b.len() == ARMS.len()),
        "incomplete four-arm trial"
    );
    let matched: Vec<_> = blocks
        .values()
        .filter(|b| b.values().all(|r| r.verdict == Verdict::Pass))
        .collect();
    let mut arms = Vec::new();
    for arm in ARMS {
        let attempts = || blocks.values().map(|b| b[&arm]);
        let spend = |verdict| {
            attempts()
                .filter(|r| r.verdict == verdict)
                .map(|r| u64::from(r.wall_ms))
                .sum::<u64>()
        };
        let (mut action_receipts, mut action_hits, mut action_misses) = (0_u64, 0_u64, 0_u64);
        let mut miss_wall_ms = 0_u64;
        for r in attempts() {
            let missed = match &r.cache {
                Some(Cache::Actions { hits, misses, .. }) => {
                    action_receipts += 1;
                    action_hits += u64::from(*hits);
                    action_misses += u64::from(*misses);
                    *misses > 0
                }
                Some(Cache::ReaderCacheMiss {}) => true,
                _ => false,
            };
            if missed {
                miss_wall_ms += u64::from(r.wall_ms);
            }
        }
        let paired = |baseline: Arm, cost: fn(&Row) -> u64| {
            distribution(
                matched
                    .iter()
                    .map(|b| cost(b[&baseline]) as f64 / cost(b[&arm]) as f64),
            )
        };
        let consumer = |row: &Row| u64::from(row.wall_ms);
        arms.push(json!({
            "arm":arm, "attempts":blocks.len(),
            "terminal_misses":attempts().filter(|r| r.verdict == Verdict::Miss).count(), "terminal_miss_wall_ms":spend(Verdict::Miss),
            "failures":attempts().filter(|r| r.verdict == Verdict::Failed).count(), "failed_wall_ms":spend(Verdict::Failed),
            "kiri_final_hits":attempts().filter(|r| matches!(r.cache, Some(Cache::Hit(_)))).count(),
            "kiri_reader_misses":attempts().filter(|r| matches!(r.cache, Some(Cache::ReaderCacheMiss {}))).count(),
            "miss_affected_wall_ms":miss_wall_ms,
            "reclient_actions":(action_receipts > 0).then(|| json!({"receipts":action_receipts, "hits":action_hits, "misses":action_misses})),
            "all_setup_ms":attempts().map(|r| u64::from(r.setup_ms)).sum::<u64>(),
            "all_producer_ms":attempts().map(|r| u64::from(r.producer_ms)).sum::<u64>(),
            "all_consumer_wall_ms":attempts().map(|r| u64::from(r.wall_ms)).sum::<u64>(),
            "matched_wall_ms":distribution(matched.iter().map(|b| f64::from(b[&arm].wall_ms))),
            "paired_cargo_over_arm":paired(Cargo, consumer),
            "paired_cargo_over_arm_with_producer":paired(Cargo, Row::seeded_ms),
            "paired_reclient_over_arm":paired(Reclient, consumer),
            "paired_reclient_over_arm_with_producer":paired(Reclient, Row::seeded_ms),
        }));
    }
    Ok(
        json!({"case":case,"attempted_blocks":blocks.len(),"all_pass_blocks":matched.len(),"arms":arms}),
    )
}

fn main() -> Result<()> {
    let rows: Vec<Row> = serde_json::from_reader(io::stdin().lock())
        .context("expected a sanitized JSON array on stdin")?;
    println!("{}", serde_json::to_string_pretty(&compare(&rows)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(trial: u32) -> Vec<Value> {
        ARMS.into_iter().map(|arm| {
            let cache = match arm {
                Cargo => Value::Null,
                Reclient => json!({"kind":"actions", "hits":2, "misses":1, "remote_executions":0}),
                _ => json!({"kind":"hit", "role":"reader", "compiles":0, "probes":0, "unit_reads":0,
                    "payload_objects":1, "manifest_bytes":5, "payload_bytes":7, "requested_bytes":7,
                    "storage":{"lookup_attempts":1, "read_attempts":2, "cas_download_bytes":12,
                    "cas_upload_bytes":0, "rpcs":if arm == KiriShared {3} else {0}, "ac_updates":0,"write_attempts":0}}),
            };
            json!({"trial":trial,"arm":arm,"case":{"workload":"1".repeat(64),"toolchain":"2".repeat(64),
                "revision":"3".repeat(40),"target_state":"empty","harnesses":1,"tests":1},
                "verdict":"pass","coverage":{"inventory":Blob::bytes(b"outputs"), "test_results":Blob::bytes(b"tests"),"test_count":1,"launched":1},
                "wall_ms":if arm == Cargo {40} else {20}, "setup_ms":5,"producer_ms":if arm == Cargo {0} else {60}, "cache":cache})
        }).collect()
    }

    fn report(rows: Vec<Value>) -> Result<Value> {
        compare(&serde_json::from_value::<Vec<Row>>(Value::Array(rows))?)
    }

    #[test]
    fn reclient_comparison_counts_the_cost_of_seeding_both_arms() -> Result<()> {
        let mut rows = block(1);
        rows[2]["wall_ms"] = json!(60);
        let r = report(rows)?;
        let shared = &r["arms"][3];
        assert_eq!(shared["paired_reclient_over_arm"]["median"], json!(3.0));
        assert_eq!(
            shared["paired_reclient_over_arm_with_producer"]["median"],
            json!(1.5)
        );
        Ok(())
    }

    #[test]
    fn charges_all_attempts_but_compares_only_complete_pairs() -> Result<()> {
        let mut rows = block(1);
        let mut second = block(2);
        second[0]["wall_ms"] = json!(80);
        rows.extend(second);
        let mut third = block(3);
        third[1]["cache"] = json!({"kind":"reader-cache-miss"});
        third[1]["verdict"] = json!("miss");
        third[1]["coverage"] = Value::Null;
        third[3]["verdict"] = json!("failed"); // a real restore can still fail its tests
        third[3]["coverage"] = Value::Null;
        rows.extend(third);
        rows.reverse();
        let r = report(rows)?;
        let local = &r["arms"][1];
        assert_eq!(local["attempts"], 3);
        assert_eq!(
            local["paired_cargo_over_arm"],
            json!({"min":2.,"median":3.,"max":4.,"n":2})
        );
        assert_eq!(local["paired_cargo_over_arm_with_producer"]["median"], 0.75);
        assert_eq!(local["all_consumer_wall_ms"], 60);
        assert_eq!(local["all_producer_ms"], 180);
        assert_eq!(local["all_setup_ms"], 15);
        assert_eq!(local["terminal_miss_wall_ms"], 20);
        assert_eq!(r["arms"][3]["failed_wall_ms"], 20);
        assert_eq!(
            r["arms"][2]["reclient_actions"],
            json!({"receipts":3,"hits":6,"misses":3})
        );
        Ok(())
    }

    #[test]
    fn rejects_missing_or_duplicate_arms_and_unmatched_receipts() {
        let mut rows = block(1);
        rows.push(rows[0].clone());
        assert!(report(rows).is_err());
        assert!(report(block(1)[1..].to_vec()).is_err());
        for (path, bad) in [
            ("/case/workload", json!("4".repeat(64))),
            ("/case/toolchain", json!("4".repeat(64))),
            ("/case/revision", json!("4".repeat(40))),
            ("/case/target_state", json!("retained")),
            ("/coverage", Value::Null),
            ("/coverage/launched", json!(0)),
            ("/coverage/test_count", json!(0)),
            ("/coverage/test_results", json!(Blob::bytes(b"different"))),
            ("/coverage/inventory", json!(Blob::bytes(b"different"))),
            ("/producer_ms", json!(0)),
            ("/setup_ms", json!(21)),
            ("/cache/compiles", json!(1)),
            ("/cache/role", json!("writer")),
            ("/cache/requested_bytes", json!(0)),
            ("/cache/storage/write_attempts", Value::Null),
            ("/cache/storage/ac_updates", json!(1)),
            ("/cache/storage/read_attempts", json!(1)),
            ("/cache/storage/cas_download_bytes", json!(11)),
            ("/cache/storage/rpcs", json!(0)),
        ] {
            let mut rows = block(1);
            *rows[3].pointer_mut(path).unwrap() = bad;
            assert!(report(rows).is_err(), "accepted {path}");
        }
        let mut rows = block(1);
        rows[2]["cache"]["remote_executions"] = json!(1);
        assert!(report(rows).is_err());
    }

    #[test]
    fn a_recovered_miss_counts_but_a_failed_run_never_yields_a_ratio() -> Result<()> {
        let mut rows = block(1);
        rows[1]["cache"] = json!({"kind":"reader-cache-miss"});
        let r = report(rows.clone())?;
        assert_eq!(r["arms"][1]["miss_affected_wall_ms"], 20);
        assert_eq!(r["arms"][1]["kiri_final_hits"], 0);
        assert_eq!(r["all_pass_blocks"], 1);
        rows[0]["verdict"] = json!("failed");
        rows[0]["coverage"] = Value::Null;
        assert_eq!(
            report(rows)?["arms"][1]["paired_cargo_over_arm"],
            json!({"n":0})
        );
        Ok(())
    }
}
