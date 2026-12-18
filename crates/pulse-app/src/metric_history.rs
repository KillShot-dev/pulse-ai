//! MetricHistory — persistent metric history for Pulse AI.
//!
//! A SQLite store (history.db, beside the event journal's
//! history.jsonl in the app's runtime directory) holding per-metric
//! aggregates of the enriched telemetry samples: avg / min / max /
//! count per time bucket. The event journal stays events; this is
//! the metric history next to it.
//!
//! Retention design adapted from Beszel (MIT, Copyright (c) 2024
//! henrygd): samples are aggregated into 1-minute base rows, then
//! rolled up through widening tiers, each kept for a bounded window —
//!   1m rows   kept 1 hour
//!   10m rows  kept 12 hours
//!   20m rows  kept 24 hours
//!   120m rows kept 7 days
//!   480m rows kept 30 days
//! Rollups are count-weighted (a coarser bucket's avg is the
//! count-weighted mean of the finer buckets' avgs; min is the min of
//! mins, max the max of maxes, counts sum), so a rolled-up bucket is
//! exactly the aggregate of the samples beneath it. A bucket is only
//! rolled up once its whole interval has elapsed, and a tier's rows
//! are only deleted after they have been rolled into the next tier,
//! so the chain is lossless until the 30-day horizon. Minutes with
//! no samples (app asleep or closed) stay gaps: no rows, no backfill.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

use crate::monitors::EnrichedSample;

/// One retention tier: bucket width + how long its rows are kept
/// (epoch seconds). Index 0 is the base table (metric_1m); the rest
/// live in metric_rollup, keyed by width.
struct Tier {
    width: i64,
    retention: i64,
}

const TIERS: [Tier; 5] = [
    Tier { width: 60, retention: 3_600 },         // 1m, kept 1 hour
    Tier { width: 600, retention: 43_200 },       // 10m, kept 12 hours
    Tier { width: 1_200, retention: 86_400 },     // 20m, kept 24 hours
    Tier { width: 7_200, retention: 604_800 },    // 120m, kept 7 days
    Tier { width: 28_800, retention: 2_592_000 }, // 480m, kept 30 days
];

/// Rollup + expiry runs at most this often (seconds).
const MAINTENANCE_INTERVAL: i64 = 600;

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS metric_1m (
    metric       TEXT    NOT NULL,
    bucket_start INTEGER NOT NULL,
    avg          REAL    NOT NULL,
    min          REAL    NOT NULL,
    max          REAL    NOT NULL,
    count        INTEGER NOT NULL,
    PRIMARY KEY (metric, bucket_start)
);
CREATE TABLE IF NOT EXISTS metric_rollup (
    tier         INTEGER NOT NULL,
    metric       TEXT    NOT NULL,
    bucket_start INTEGER NOT NULL,
    avg          REAL    NOT NULL,
    min          REAL    NOT NULL,
    max          REAL    NOT NULL,
    count        INTEGER NOT NULL,
    PRIMARY KEY (tier, metric, bucket_start)
);
";

/// avg / min / max / count for one metric in one bucket.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Agg {
    pub avg: f64,
    pub min: f64,
    pub max: f64,
    pub count: i64,
}

fn bucket_floor(ts: i64, width: i64) -> i64 {
    ts.div_euclid(width) * width
}

/// The scalar metrics persisted per sample, as (name, value) pairs.
/// Optional fields contribute only when present.
fn sample_metrics(s: &EnrichedSample) -> [(&'static str, Option<f64>); 10] {
    [
        ("cpu_util", Some(s.cpu_util)),
        ("gpu_util", s.gpu_util),
        ("gpu_w", s.gpu_w),
        ("mem_used", Some(s.mem_used as f64)),
        ("mem_total", Some(s.mem_total as f64)),
        ("mem_pressure", Some(s.mem_pressure as f64)),
        ("swap_used", Some(s.swap_used as f64)),
        ("swap_total", Some(s.swap_total as f64)),
        ("thermal", Some(s.thermal as f64)),
        ("temp_max", s.temp_max),
    ]
}

/// Aggregate the samples whose timestamps fall in
/// [bucket_start, bucket_start + 60) into one Agg per metric.
/// Metrics with no present value in the bucket produce no row.
pub fn aggregate_bucket<'a>(
    samples: impl Iterator<Item = &'a EnrichedSample>,
    bucket_start: i64,
) -> Vec<(&'static str, Agg)> {
    // Per-metric running (sum, min, max, count).
    let mut acc: BTreeMap<&'static str, (f64, f64, f64, i64)> = BTreeMap::new();
    let lo = bucket_start as f64;
    let hi = (bucket_start + TIERS[0].width) as f64;
    for s in samples {
        if s.ts < lo || s.ts >= hi {
            continue;
        }
        for (name, value) in sample_metrics(s) {
            if let Some(v) = value {
                let e = acc.entry(name).or_insert((0.0, v, v, 0));
                e.0 += v;
                if v < e.1 {
                    e.1 = v;
                }
                if v > e.2 {
                    e.2 = v;
                }
                e.3 += 1;
            }
        }
    }
    acc.into_iter()
        .map(|(name, (sum, min, max, count))| {
            (
                name,
                Agg {
                    avg: sum / count as f64,
                    min,
                    max,
                    count,
                },
            )
        })
        .collect()
}

/// Roll every fully-elapsed `dst_width` bucket present in the source
/// tier up into metric_rollup, count-weighted. Re-running recomputes
/// the same values from the same source rows (INSERT OR REPLACE), so
/// maintenance is idempotent.
fn rollup(tx: &rusqlite::Transaction, src_index: usize, dst_width: i64, now: i64) -> rusqlite::Result<()> {
    if src_index == 0 {
        tx.execute(
            "INSERT OR REPLACE INTO metric_rollup
                 (tier, metric, bucket_start, avg, min, max, count)
             SELECT ?1, metric, (bucket_start / ?1) * ?1,
                    SUM(avg * count) / SUM(count), MIN(min), MAX(max), SUM(count)
             FROM metric_1m
             WHERE (bucket_start / ?1) * ?1 + ?1 <= ?2
             GROUP BY metric, (bucket_start / ?1) * ?1",
            rusqlite::params![dst_width, now],
        )?;
    } else {
        tx.execute(
            "INSERT OR REPLACE INTO metric_rollup
                 (tier, metric, bucket_start, avg, min, max, count)
             SELECT ?1, metric, (bucket_start / ?1) * ?1,
                    SUM(avg * count) / SUM(count), MIN(min), MAX(max), SUM(count)
             FROM metric_rollup
             WHERE tier = ?3 AND (bucket_start / ?1) * ?1 + ?1 <= ?2
             GROUP BY metric, (bucket_start / ?1) * ?1",
            rusqlite::params![dst_width, now, TIERS[src_index].width],
        )?;
    }
    Ok(())
}

/// Delete one tier's rows whose bucket starts before `cutoff`.
fn delete_expired(tx: &rusqlite::Transaction, tier_index: usize, cutoff: i64) -> rusqlite::Result<()> {
    if tier_index == 0 {
        tx.execute(
            "DELETE FROM metric_1m WHERE bucket_start < ?1",
            rusqlite::params![cutoff],
        )?;
    } else {
        tx.execute(
            "DELETE FROM metric_rollup WHERE tier = ?1 AND bucket_start < ?2",
            rusqlite::params![TIERS[tier_index].width, cutoff],
        )?;
    }
    Ok(())
}

/// One serialized time-series bucket returned to the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HistoryPoint {
    pub ts: i64,
    pub avg: f64,
    pub min: f64,
    pub max: f64,
    pub count: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MetricSeries {
    pub metric: String,
    pub points: Vec<HistoryPoint>,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub latest: Option<f64>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HistoryQueryResult {
    pub range: String,
    pub bucket_seconds: i64,
    pub window_seconds: i64,
    pub series: BTreeMap<String, MetricSeries>,
}

/// Map a UI range key ("1h" | "12h" | "24h" | "7d" | "30d") to its
/// tier index in TIERS. Unknown values fall back to "1h".
pub fn range_to_tier(range: &str) -> (&'static str, usize) {
    match range {
        "12h" => ("12h", 1),
        "24h" => ("24h", 2),
        "7d" => ("7d", 3),
        "30d" => ("30d", 4),
        _ => ("1h", 0),
    }
}

pub struct MetricHistory {
    conn: Mutex<Option<Connection>>,
    /// Last 1-minute bucket (epoch seconds, aligned) already flushed
    /// from the ring. Minutes at or before it are never revisited —
    /// a restart therefore leaves a gap instead of backfilling.
    flushed_through: Mutex<i64>,
    /// Epoch seconds of the last rollup + expiry run.
    last_maintenance: Mutex<Option<i64>>,
}

impl MetricHistory {
    /// Open (creating if needed) history.db in the app's runtime
    /// directory. A store that cannot be opened degrades to a no-op:
    /// metric history must never take the app down with it.
    pub fn new(dir: &Path) -> MetricHistory {
        let conn = Connection::open(dir.join("history.db")).ok();
        MetricHistory::with_conn(conn, crate::now_epoch() as i64)
    }

    fn with_conn(conn: Option<Connection>, now: i64) -> MetricHistory {
        if let Some(c) = &conn {
            let _ = c.execute_batch(SCHEMA);
        }
        MetricHistory {
            conn: Mutex::new(conn),
            flushed_through: Mutex::new(bucket_floor(now, TIERS[0].width) - TIERS[0].width),
            last_maintenance: Mutex::new(None),
        }
    }

    /// True when a minute boundary has passed that the ring flush
    /// has not covered yet. Cheap: one lock + one compare.
    pub fn minute_flush_due(&self, now: i64) -> bool {
        bucket_floor(now, TIERS[0].width) - TIERS[0].width
            > *self.flushed_through.lock().unwrap()
    }

    /// Flush every completed minute not yet flushed: aggregate the
    /// ring's samples for each such minute and insert the base rows.
    /// Minutes with no samples in the ring insert nothing (gaps).
    pub fn flush_completed_minutes(&self, ring: &VecDeque<EnrichedSample>, now: i64) {
        let latest = bucket_floor(now, TIERS[0].width) - TIERS[0].width;
        let mut flushed = self.flushed_through.lock().unwrap();
        if latest <= *flushed {
            return;
        }
        {
            let mut guard = self.conn.lock().unwrap();
            if let Some(conn) = guard.as_mut() {
                let mut bucket = *flushed + TIERS[0].width;
                while bucket <= latest {
                    for (metric, agg) in aggregate_bucket(ring.iter(), bucket) {
                        let _ = conn.execute(
                            "INSERT OR REPLACE INTO metric_1m
                                 (metric, bucket_start, avg, min, max, count)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            rusqlite::params![
                                metric, bucket, agg.avg, agg.min, agg.max, agg.count
                            ],
                        );
                    }
                    bucket += TIERS[0].width;
                }
            }
        }
        *flushed = latest;
    }

    /// Run a closure against the store's connection, if the store
    /// opened. Disk health (disk_health.rs, Beszel item 2) persists
    /// its per-disk snapshots on this same connection instead of
    /// opening its own; the metric/rollup schema is untouched.
    pub fn with_connection<R>(&self, f: impl FnOnce(&Connection) -> R) -> Option<R> {
        let guard = self.conn.lock().unwrap();
        guard.as_ref().map(f)
    }

    /// Run rollup + expiry if the maintenance interval has elapsed.
    /// Cheap when nothing is due: one lock + one compare.
    pub fn maintenance_if_due(&self, now: i64) {
        {
            let last = self.last_maintenance.lock().unwrap();
            if let Some(t) = *last {
                if now - t < MAINTENANCE_INTERVAL {
                    return;
                }
            }
        }
        self.maintain(now);
        *self.last_maintenance.lock().unwrap() = Some(now);
    }

    /// Roll each tier up into the next (finest first), then delete
    /// each tier's expired rows. Rollup precedes expiry within the
    /// same transaction, and every tier's retention is at least the
    /// next tier's width, so an expiring row's bucket has always
    /// been rolled up before the row is deleted. Idempotent.
    pub fn maintain(&self, now: i64) {
        let mut guard = self.conn.lock().unwrap();
        let Some(conn) = guard.as_mut() else {
            return;
        };
        let Ok(tx) = conn.transaction() else {
            return;
        };
        for i in 0..TIERS.len() - 1 {
            let _ = rollup(&tx, i, TIERS[i + 1].width, now);
            let _ = delete_expired(&tx, i, now - TIERS[i].retention);
        }
        let top = TIERS.len() - 1;
        let _ = delete_expired(&tx, top, now - TIERS[top].retention);
        let _ = tx.commit();
    }

    /// Query historical aggregates for a UI range ("1h", "12h", "24h", "7d", "30d").
    /// Automatically selects the matching retention tier and computes summary
    /// statistics (weighted avg, min, max, latest) per metric.
    pub fn query_range(&self, range: &str, now: i64) -> HistoryQueryResult {
        let (canonical, tier_idx) = range_to_tier(range);
        let tier = &TIERS[tier_idx];
        let since = now - tier.retention;
        let mut raw: BTreeMap<String, Vec<HistoryPoint>> = BTreeMap::new();

        {
            let guard = self.conn.lock().unwrap();
            if let Some(conn) = guard.as_ref() {
                if tier_idx == 0 {
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT metric, bucket_start, avg, min, max, count
                         FROM metric_1m
                         WHERE bucket_start >= ?1
                         ORDER BY metric, bucket_start ASC",
                    ) {
                        if let Ok(rows) = stmt.query_map(rusqlite::params![since], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                HistoryPoint {
                                    ts: r.get(1)?,
                                    avg: r.get(2)?,
                                    min: r.get(3)?,
                                    max: r.get(4)?,
                                    count: r.get(5)?,
                                },
                            ))
                        }) {
                            for row in rows.flatten() {
                                raw.entry(row.0).or_default().push(row.1);
                            }
                        }
                    }
                } else if let Ok(mut stmt) = conn.prepare(
                    "SELECT metric, bucket_start, avg, min, max, count
                     FROM metric_rollup
                     WHERE tier = ?1 AND bucket_start >= ?2
                     ORDER BY metric, bucket_start ASC",
                ) {
                    if let Ok(rows) = stmt.query_map(rusqlite::params![tier.width, since], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            HistoryPoint {
                                ts: r.get(1)?,
                                avg: r.get(2)?,
                                min: r.get(3)?,
                                max: r.get(4)?,
                                count: r.get(5)?,
                            },
                        ))
                    }) {
                        for row in rows.flatten() {
                            raw.entry(row.0).or_default().push(row.1);
                        }
                    }
                }
            }
        }

        let mut series = BTreeMap::new();
        for (metric, points) in raw {
            let mut sum_w = 0.0;
            let mut total_c: i64 = 0;
            let mut min_v = f64::INFINITY;
            let mut max_v = f64::NEG_INFINITY;
            for p in &points {
                sum_w += p.avg * p.count as f64;
                total_c += p.count;
                if p.min < min_v {
                    min_v = p.min;
                }
                if p.max > max_v {
                    max_v = p.max;
                }
            }
            let avg = if total_c > 0 { Some(sum_w / total_c as f64) } else { None };
            let min = if min_v.is_finite() { Some(min_v) } else { None };
            let max = if max_v.is_finite() { Some(max_v) } else { None };
            let latest = points.last().map(|p| p.avg);
            series.insert(
                metric.clone(),
                MetricSeries {
                    metric,
                    points,
                    avg,
                    min,
                    max,
                    latest,
                },
            );
        }

        HistoryQueryResult {
            range: canonical.to_string(),
            bucket_seconds: tier.width,
            window_seconds: tier.retention,
            series,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::OptionalExtension;

    /// Aligned to every tier width (60 / 600 / 1200 / 7200 / 28800).
    const B: i64 = 1_699_920_000;

    fn test_store(now: i64) -> MetricHistory {
        let conn = Connection::open_in_memory().unwrap();
        MetricHistory::with_conn(Some(conn), now)
    }

    fn insert_1m(h: &MetricHistory, metric: &str, bucket: i64, agg: Agg) {
        let guard = h.conn.lock().unwrap();
        guard
            .as_ref()
            .unwrap()
            .execute(
                "INSERT INTO metric_1m (metric, bucket_start, avg, min, max, count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![metric, bucket, agg.avg, agg.min, agg.max, agg.count],
            )
            .unwrap();
    }

    fn insert_rollup(h: &MetricHistory, tier: i64, metric: &str, bucket: i64, agg: Agg) {
        let guard = h.conn.lock().unwrap();
        guard
            .as_ref()
            .unwrap()
            .execute(
                "INSERT INTO metric_rollup (tier, metric, bucket_start, avg, min, max, count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![tier, metric, bucket, agg.avg, agg.min, agg.max, agg.count],
            )
            .unwrap();
    }

    fn get_1m(h: &MetricHistory, metric: &str, bucket: i64) -> Option<Agg> {
        let guard = h.conn.lock().unwrap();
        guard
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT avg, min, max, count FROM metric_1m
                 WHERE metric = ?1 AND bucket_start = ?2",
                rusqlite::params![metric, bucket],
                |r| {
                    Ok(Agg {
                        avg: r.get(0)?,
                        min: r.get(1)?,
                        max: r.get(2)?,
                        count: r.get(3)?,
                    })
                },
            )
            .optional()
            .unwrap()
    }

    fn get_rollup(h: &MetricHistory, tier: i64, metric: &str, bucket: i64) -> Option<Agg> {
        let guard = h.conn.lock().unwrap();
        guard
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT avg, min, max, count FROM metric_rollup
                 WHERE tier = ?1 AND metric = ?2 AND bucket_start = ?3",
                rusqlite::params![tier, metric, bucket],
                |r| {
                    Ok(Agg {
                        avg: r.get(0)?,
                        min: r.get(1)?,
                        max: r.get(2)?,
                        count: r.get(3)?,
                    })
                },
            )
            .optional()
            .unwrap()
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn assert_agg(actual: Option<Agg>, avg: f64, min: f64, max: f64, count: i64) {
        let a = actual.expect("expected a row");
        assert!(approx(a.avg, avg), "avg {} != {}", a.avg, avg);
        assert!(approx(a.min, min), "min {} != {}", a.min, min);
        assert!(approx(a.max, max), "max {} != {}", a.max, max);
        assert_eq!(a.count, count, "count");
    }

    /// (a) Rollup math, including count-weighting, across two levels:
    /// 1m -> 10m -> 20m in a single maintenance run.
    #[test]
    fn rollup_math_is_count_weighted() {
        let h = test_store(B);
        // One 10m bucket: minutes of unequal weight.
        insert_1m(&h, "cpu_util", B, Agg { avg: 10.0, min: 8.0, max: 12.0, count: 1 });
        insert_1m(&h, "cpu_util", B + 60, Agg { avg: 20.0, min: 18.0, max: 22.0, count: 3 });
        // The next 10m bucket.
        insert_1m(&h, "cpu_util", B + 600, Agg { avg: 40.0, min: 40.0, max: 40.0, count: 2 });

        h.maintain(B + 1200);

        // 10m: (10*1 + 20*3) / 4 = 17.5; second bucket untouched by the first.
        assert_agg(get_rollup(&h, 600, "cpu_util", B), 17.5, 8.0, 22.0, 4);
        assert_agg(get_rollup(&h, 600, "cpu_util", B + 600), 40.0, 40.0, 40.0, 2);
        // 20m, rolled from the 10m rows in the same run:
        // (17.5*4 + 40*2) / 6 = 25.0, min of mins, max of maxes, counts summed.
        assert_agg(get_rollup(&h, 1200, "cpu_util", B), 25.0, 8.0, 40.0, 6);
    }

    /// (b) Expiry deletes only rows past each tier's window.
    #[test]
    fn expiry_deletes_only_expired_rows() {
        let h = test_store(B);
        let one = Agg { avg: 1.0, min: 1.0, max: 1.0, count: 1 };
        // Base tier (kept 1h): recent kept, boundary kept, old gone.
        insert_1m(&h, "cpu_util", B - 1800, one);
        insert_1m(&h, "thermal", B - 3600, one); // exactly at the window edge
        insert_1m(&h, "cpu_util", B - 7200, one);
        // 10m tier (kept 12h).
        insert_rollup(&h, 600, "gpu_util", B - 3600, one);
        insert_rollup(&h, 600, "gpu_util", B - 50_400, one); // 14h old
        // 480m tier (kept 30d).
        insert_rollup(&h, 28_800, "mem_used", B - 86_400, one);
        insert_rollup(&h, 28_800, "mem_used", B - 2_620_800, one); // >30d old

        h.maintain(B);

        assert!(get_1m(&h, "cpu_util", B - 1800).is_some(), "recent base row kept");
        assert!(get_1m(&h, "thermal", B - 3600).is_some(), "boundary base row kept");
        assert!(get_1m(&h, "cpu_util", B - 7200).is_none(), "expired base row deleted");
        assert!(get_rollup(&h, 600, "gpu_util", B - 3600).is_some(), "recent 10m row kept");
        assert!(get_rollup(&h, 600, "gpu_util", B - 50_400).is_none(), "expired 10m row deleted");
        assert!(get_rollup(&h, 28_800, "mem_used", B - 86_400).is_some(), "recent 480m row kept");
        assert!(get_rollup(&h, 28_800, "mem_used", B - 2_620_800).is_none(), "expired 480m row deleted");
    }

    /// (c) A second maintenance run at the same instant changes nothing.
    #[test]
    fn maintenance_is_idempotent() {
        let h = test_store(B);
        insert_1m(&h, "cpu_util", B - 7200, Agg { avg: 10.0, min: 9.0, max: 11.0, count: 2 });
        insert_1m(&h, "cpu_util", B - 7140, Agg { avg: 20.0, min: 19.0, max: 21.0, count: 1 });
        insert_1m(&h, "cpu_util", B - 1800, Agg { avg: 30.0, min: 29.0, max: 31.0, count: 5 });
        insert_rollup(&h, 600, "gpu_util", B - 50_400, Agg { avg: 5.0, min: 4.0, max: 6.0, count: 7 });
        insert_rollup(&h, 28_800, "mem_used", B - 2_620_800, Agg { avg: 7.0, min: 7.0, max: 7.0, count: 3 });

        fn dump(h: &MetricHistory) -> Vec<(i64, String, i64, f64, f64, f64, i64)> {
            let guard = h.conn.lock().unwrap();
            let conn = guard.as_ref().unwrap();
            let mut out = Vec::new();
            for (sql, args) in [
                ("SELECT 60, metric, bucket_start, avg, min, max, count FROM metric_1m ORDER BY metric, bucket_start", false),
                ("SELECT tier, metric, bucket_start, avg, min, max, count FROM metric_rollup ORDER BY tier, metric, bucket_start", true),
            ] {
                let _ = args;
                let mut stmt = conn.prepare(sql).unwrap();
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, f64>(3)?,
                            r.get::<_, f64>(4)?,
                            r.get::<_, f64>(5)?,
                            r.get::<_, i64>(6)?,
                        ))
                    })
                    .unwrap();
                for row in rows {
                    out.push(row.unwrap());
                }
            }
            out
        }

        h.maintain(B);
        let first = dump(&h);
        assert!(!first.is_empty());
        h.maintain(B);
        let second = dump(&h);
        h.maintain(B);
        let third = dump(&h);
        assert_eq!(first, second, "second run changed the store");
        assert_eq!(second, third, "third run changed the store");
    }

    /// (d) The 1-minute aggregation from synthetic samples produces
    /// the expected base rows — via the pure aggregator and via the
    /// ring flush into the database.
    #[test]
    fn minute_aggregation_from_samples() {
        fn sample(ts: f64, cpu: f64, gpu: Option<f64>) -> EnrichedSample {
            EnrichedSample {
                ts,
                cpu_util: cpu,
                gpu_util: gpu,
                gpu_w: Some(10.0),
                mem_used: 100,
                mem_total: 200,
                mem_pressure: 1,
                swap_used: 0,
                swap_total: 1000,
                thermal: 0,
                temp_max: Some(60.0),
            }
        }
        let samples = vec![
            sample(B as f64 - 1.0, 999.0, Some(1.0)), // before the bucket: excluded
            sample(B as f64, 10.0, Some(50.0)),
            sample(B as f64 + 20.0, 20.0, None), // gpu absent: not counted
            sample(B as f64 + 59.0, 30.0, Some(70.0)),
            sample(B as f64 + 60.0, 999.0, Some(1.0)), // next bucket: excluded
        ];

        let rows = aggregate_bucket(samples.iter(), B);
        let by_name = |name: &str| rows.iter().find(|(n, _)| *n == name).map(|(_, a)| *a);
        assert_agg(by_name("cpu_util"), 20.0, 10.0, 30.0, 3);
        assert_agg(by_name("gpu_util"), 60.0, 50.0, 70.0, 2);
        assert_agg(by_name("mem_used"), 100.0, 100.0, 100.0, 3);
        assert_agg(by_name("temp_max"), 60.0, 60.0, 60.0, 3);

        // The flush path lands the same aggregates as base rows, and
        // a later flush with no new samples adds nothing (gap).
        let h = test_store(B + 30); // opened mid-minute B
        let mut ring: VecDeque<EnrichedSample> = VecDeque::new();
        for s in &samples {
            ring.push_back(*s);
        }
        assert!(h.minute_flush_due(B + 75));
        h.flush_completed_minutes(&ring, B + 75);
        assert_agg(get_1m(&h, "cpu_util", B), 20.0, 10.0, 30.0, 3);
        assert_agg(get_1m(&h, "gpu_util", B), 60.0, 50.0, 70.0, 2);
        h.flush_completed_minutes(&ring, B + 3600);
        // The B+60 sample belongs to the next minute and lands there;
        // minutes the ring holds no samples for stay gaps.
        assert_agg(get_1m(&h, "cpu_util", B + 60), 999.0, 999.0, 999.0, 1);
        assert!(get_1m(&h, "cpu_util", B + 120).is_none(), "no samples, no row");
    }

    #[test]
    fn query_range_selects_tier_and_computes_stats() {
        let h = test_store(B);
        insert_1m(&h, "cpu_util", B - 120, Agg { avg: 20.0, min: 10.0, max: 30.0, count: 2 });
        insert_1m(&h, "cpu_util", B - 60, Agg { avg: 50.0, min: 40.0, max: 60.0, count: 2 });
        insert_rollup(&h, 600, "cpu_util", B - 1200, Agg { avg: 25.0, min: 15.0, max: 35.0, count: 4 });

        let r1h = h.query_range("1h", B);
        assert_eq!(r1h.range, "1h");
        assert_eq!(r1h.bucket_seconds, 60);
        let cpu = r1h.series.get("cpu_util").expect("cpu series");
        assert_eq!(cpu.points.len(), 2);
        assert!(approx(cpu.avg.unwrap(), 35.0));
        assert!(approx(cpu.min.unwrap(), 10.0));
        assert!(approx(cpu.max.unwrap(), 60.0));
        assert!(approx(cpu.latest.unwrap(), 50.0));

        let r12h = h.query_range("12h", B);
        assert_eq!(r12h.bucket_seconds, 600);
        assert_eq!(r12h.series.get("cpu_util").unwrap().points.len(), 1);
    }
}
