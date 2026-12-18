// SPDX-License-Identifier: GPL-2.0-only
// Native big-endian Device Tree (`ddrc_strategy`) parser with full 4-band / 6-band
// temperature support, top-level & per-battery_type resolution, dual-ratio scaling,
// and 16 structural anti-poison invariants.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DdrcRow {
    pub cycle_thr: u32,
    pub vbat0_mv: u32, // shutdown voltage vote
    pub vbat1_mv: u32, // gauge termination voltage
    pub idx: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DtSpec {
    pub ddrc_dir: PathBuf,
    pub batt_node: String,
    pub is_top_level: bool,
    pub uv_thr_mv: Option<i32>,
    pub ratio_range: Vec<u32>,
    pub temp_range: Vec<i32>, // len 3 => 4 bands, len 5 => 6 bands
    pub fresh_vbat0_mv: i32,
    pub fresh_vbat1_mv: i32,
    pub table_min_v1_mv: i32,
    pub table_max_v1_mv: i32,
    pub dual_ddrc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdrcEval {
    pub batt_node: String,
    pub ratio: i64,
    pub region: usize,
    pub region_name: &'static str,
    pub temp_idx: usize,
    pub temp_name: &'static str,
    pub vbat0_mv: i32,
    pub vbat1_mv: i32,
}

const RATIO_DIRS: [&str; 6] = [
    "strategy_ratio_range_min",
    "strategy_ratio_range_low",
    "strategy_ratio_range_mid_low",
    "strategy_ratio_range_mid",
    "strategy_ratio_range_mid_high",
    "strategy_ratio_range_high",
];

const TEMP_NAMES_4: [&str; 4] = [
    "strategy_temp_cold",
    "strategy_temp_cool",
    "strategy_temp_normal",
    "strategy_temp_warm",
];

const TEMP_NAMES_6: [&str; 6] = [
    "strategy_temp_0",
    "strategy_temp_1",
    "strategy_temp_2",
    "strategy_temp_3",
    "strategy_temp_4",
    "strategy_temp_5",
];

pub fn parse_be_u32_vec(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

pub fn parse_be_i32_vec(bytes: &[u8]) -> Option<Vec<i32>> {
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(i32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

pub fn read_be_u32_vec(path: &Path) -> Option<Vec<u32>> {
    let bytes = fs::read(path).ok()?;
    parse_be_u32_vec(&bytes)
}

pub fn read_be_i32_vec(path: &Path) -> Option<Vec<i32>> {
    let bytes = fs::read(path).ok()?;
    parse_be_i32_vec(&bytes)
}

/// Parse and structurally validate a 16-byte-per-row DDRC strategy table.
/// Enforces: non-empty, 16B aligned, 1..=8 rows, first cycle_thr == 0,
/// monotonically non-decreasing cycle_thr, and all voltages in [2000, 5000] mV.
pub fn parse_ddrc_table(bytes: &[u8]) -> Result<Vec<DdrcRow>, String> {
    if bytes.is_empty() {
        return Err("empty".to_string());
    }
    if bytes.len() % 16 != 0 {
        return Err(format!("size={}", bytes.len()));
    }
    let rows = bytes.len() / 16;
    if !(1..=8).contains(&rows) {
        return Err(format!("rows={}", rows));
    }

    let mut out = Vec::with_capacity(rows);
    let mut prev_f0: Option<u32> = None;
    for (i, chunk) in bytes.chunks_exact(16).enumerate() {
        let f0 = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let v0 = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let v1 = u32::from_be_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        let idx = u32::from_be_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);

        if !(2000..=5000).contains(&v0) || !(2000..=5000).contains(&v1) {
            return Err(format!("volt_range(v0={},v1={})", v0, v1));
        }
        if i == 0 {
            if f0 != 0 {
                return Err(format!("f0_base({})", f0));
            }
        } else if let Some(prev) = prev_f0 {
            if f0 < prev {
                return Err(format!("f0_order({}<{})", f0, prev));
            }
        }
        prev_f0 = Some(f0);
        out.push(DdrcRow {
            cycle_thr: f0,
            vbat0_mv: v0,
            vbat1_mv: v1,
            idx,
        });
    }
    Ok(out)
}

/// Locate the authoritative `ddrc_strategy` directory under `mms_gauge_dt_dir`.
///
/// Precedence (verified across all 43 OPlus DDRC models):
/// 1. `<dtb>/<battery_type>/ddrc_strategy` when `battery_type` matches an existing child node
///    (prevents hitting top-level decoy on OnePlus 13 / GT7 Pro / GT8 Pro / Ace 3 Pro / Ace 5 / GT6).
/// 2. If child directories with `ddrc_strategy` exist:
///    - If `battery_type` is known and differs from the only scanned child, fail closed (never guess).
///    - If `battery_type` is empty/unknown, use the first child directory.
/// 3. Otherwise (37/43 models have NO `<battery_type>` child), use `<dtb>/ddrc_strategy`
///    (or `<dtb>/ddrc_strategy_0` for dual-table configs).
pub fn locate_ddrc_dir(
    mms_gauge_dt: &Path,
    battery_type: Option<&str>,
) -> Result<(PathBuf, String, bool, bool), String> {
    if !mms_gauge_dt.is_dir() {
        return Err(format!("mms_gauge DT dir missing: {}", mms_gauge_dt.display()));
    }
    let bt = battery_type.map(|s| s.trim()).filter(|s| !s.is_empty());

    // 1. Exact battery_type child (`ddrc_strategy` or `ddrc_strategy_0`)
    if let Some(b) = bt {
        for sub_name in &["ddrc_strategy", "ddrc_strategy_0"] {
            let cand = mms_gauge_dt.join(b).join(sub_name);
            if cand.is_dir() {
                let dual = mms_gauge_dt.join(b).join("ddrc_strategy_1").is_dir();
                return Ok((cand, b.to_string(), false, dual));
            }
        }
    }

    // 2. Scan child directories for `<child>/ddrc_strategy` or `<child>/ddrc_strategy_0`
    let mut child_candidates: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(mms_gauge_dt) {
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_dir() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name.starts_with("ddrc_strategy") {
                    continue;
                }
                for sub_name in &["ddrc_strategy", "ddrc_strategy_0"] {
                    let sub = p.join(sub_name);
                    if sub.is_dir() {
                        child_candidates.push((name.clone(), sub));
                        break;
                    }
                }
            }
        }
    }
    child_candidates.sort_by(|a, b| a.0.cmp(&b.0));

    if !child_candidates.is_empty() {
        if let Some(b) = bt {
            let first = &child_candidates[0];
            if first.0 != b {
                return Err(format!(
                    "battery_type={} mismatches child node={}",
                    b, first.0
                ));
            }
        } else if child_candidates.len() > 1 {
            return Err(format!(
                "ambiguous multiple battery_type nodes ({}) without battery_type sysfs",
                child_candidates.len()
            ));
        }
        let (cname, cpath) = &child_candidates[0];
        let dual = mms_gauge_dt.join(cname).join("ddrc_strategy_1").is_dir();
        return Ok((cpath.clone(), cname.clone(), false, dual));
    }

    // 3. Top-level `<dtb>/ddrc_strategy` (or `ddrc_strategy_0`) — standard on 37/43 models
    let top = mms_gauge_dt.join("ddrc_strategy");
    if top.is_dir() {
        let dual = mms_gauge_dt.join("ddrc_strategy_1").is_dir();
        return Ok((top, bt.unwrap_or("default").to_string(), true, dual));
    }
    let top0 = mms_gauge_dt.join("ddrc_strategy_0");
    if top0.is_dir() {
        let dual = mms_gauge_dt.join("ddrc_strategy_1").is_dir();
        return Ok((top0, bt.unwrap_or("default").to_string(), true, dual));
    }

    Err(format!(
        "no ddrc_strategy found under {}",
        mms_gauge_dt.display()
    ))
}

fn read_uv_thr_for_node(mms_gauge_dt: &Path, ddrc_dir: &Path) -> Option<i32> {
    // Check parent of ddrc_strategy first (e.g. <dtb>/<btype>/deep_spec,uv_thr), then <dtb>/deep_spec,uv_thr
    let mut dirs = Vec::new();
    if let Some(parent) = ddrc_dir.parent() {
        dirs.push(parent.to_path_buf());
    }
    if !dirs.iter().any(|d| d == mms_gauge_dt) {
        dirs.push(mms_gauge_dt.to_path_buf());
    }
    for d in dirs {
        if let Some(vals) = read_be_u32_vec(&d.join("deep_spec,uv_thr")) {
            if let Some(&v) = vals.first() {
                if (2000..=4000).contains(&v) {
                    return Some(v as i32);
                }
            }
        }
    }
    None
}

/// Probe full DT DDRC metadata including fresh 0-cycle baseline voltages and min/max bounds.
pub fn probe_dt_spec(mms_gauge_dt: &Path, battery_type: Option<&str>) -> Result<DtSpec, String> {
    let (ddrc_dir, batt_node, is_top_level, dual_ddrc) = locate_ddrc_dir(mms_gauge_dt, battery_type)?;

    let ratio_range = read_be_u32_vec(&ddrc_dir.join("oplus,ratio_range"))
        .ok_or_else(|| "missing oplus,ratio_range".to_string())?;
    if ratio_range.len() != 5 {
        return Err(format!("ratio_range len={} (expected 5)", ratio_range.len()));
    }
    if ratio_range.windows(2).any(|w| w[0] > w[1]) {
        return Err(format!("non-monotonic ratio_range: {:?}", ratio_range));
    }

    let temp_range = read_be_i32_vec(&ddrc_dir.join("oplus,temp_range"))
        .ok_or_else(|| "missing oplus,temp_range".to_string())?;
    if temp_range.len() != 3 && temp_range.len() != 5 {
        return Err(format!(
            "temp_range len={} (expected 3 or 5)",
            temp_range.len()
        ));
    }
    if temp_range.windows(2).any(|w| w[0] > w[1]) {
        return Err(format!("non-monotonic temp_range: {:?}", temp_range));
    }

    let temp_names: &[&str] = if temp_range.len() == 5 {
        &TEMP_NAMES_6
    } else {
        &TEMP_NAMES_4
    };
    let room_temp_name = if temp_range.len() == 5 {
        "strategy_temp_4" // 20~35°C in 6-band layout [-100, 0, 100, 200, 350]
    } else {
        "strategy_temp_normal" // 10~35°C in 4-band layout [-50, 100, 350]
    };

    // Read fresh room-temp table (`strategy_ratio_range_min/<room_temp_name>`)
    let min_dir = ddrc_dir.join(RATIO_DIRS[0]);
    let fresh_bytes = fs::read(min_dir.join(room_temp_name))
        .map_err(|_| format!("missing fresh table {}/{}", RATIO_DIRS[0], room_temp_name))?;
    let fresh_rows = parse_ddrc_table(&fresh_bytes)?;

    // Some tables have a 15-cycle break-in row at f0=0 slightly above f0=15 (e.g. OP13: 3100 -> 3000/3060).
    // Take the lowest baseline among rows with cycle_thr <= 15 as the true fresh baseline.
    let mut fresh_v0 = fresh_rows[0].vbat0_mv;
    let mut fresh_v1 = fresh_rows[0].vbat1_mv;
    for r in &fresh_rows {
        if r.cycle_thr <= 15 {
            fresh_v0 = fresh_v0.min(r.vbat0_mv);
            fresh_v1 = fresh_v1.min(r.vbat1_mv);
        }
    }

    // Scan min/max v1 across all present tables for dynamic validation bounds
    let mut tmin = i32::MAX;
    let mut tmax = i32::MIN;
    for rdir in &RATIO_DIRS {
        let pdir = ddrc_dir.join(rdir);
        if !pdir.is_dir() {
            continue;
        }
        for tname in temp_names {
            if let Ok(b) = fs::read(pdir.join(tname)) {
                if let Ok(rows) = parse_ddrc_table(&b) {
                    for r in rows {
                        tmin = tmin.min(r.vbat1_mv as i32);
                        tmax = tmax.max(r.vbat1_mv as i32);
                    }
                }
            }
        }
    }
    if tmin == i32::MAX {
        tmin = fresh_v1 as i32;
        tmax = fresh_v1 as i32;
    }

    let uv_thr_mv = read_uv_thr_for_node(mms_gauge_dt, &ddrc_dir);

    Ok(DtSpec {
        ddrc_dir,
        batt_node,
        is_top_level,
        uv_thr_mv,
        ratio_range,
        temp_range,
        fresh_vbat0_mv: fresh_v0 as i32,
        fresh_vbat1_mv: fresh_v1 as i32,
        table_min_v1_mv: tmin,
        table_max_v1_mv: tmax,
        dual_ddrc,
    })
}

/// Evaluate a pre-probed `DtSpec` without re-scanning all DTBO table files.
pub fn eval_ddrc_with_spec(
    spec: &DtSpec,
    counts: i64,
    cc: i64,
    cali: i64,
    temp_01c: Option<i32>,
) -> Result<DdrcEval, String> {
    if !(0..=1_000_000).contains(&counts) {
        return Err(format!("counts out of range: {}", counts));
    }
    if !(0..=1_000_000).contains(&cc) {
        return Err(format!("cc out of range: {}", cc));
    }
    if !(0..=10_000).contains(&cali) {
        return Err(format!("count_cali out of range: {}", cali));
    }

    // Determine whether ratio_range uses 1x scale (e.g. [2,3,5,7,9] on PJX110/RMX3800)
    // or standard 10x scale ([20,30,50,70,90]).
    let scale = if spec.ratio_range.last().copied().unwrap_or(90) <= 15 {
        1i64
    } else {
        10i64
    };
    let ratio = if cc > 0 && cc < 5000 {
        (scale * counts) / cc
    } else {
        scale * counts
    };

    // b.hs (>=): ascend region for each threshold met
    let mut region = 0usize;
    for (i, &thr) in spec.ratio_range.iter().enumerate() {
        if ratio >= thr as i64 {
            region = i + 1;
        }
    }
    let region = region.min(RATIO_DIRS.len() - 1);
    let region_name = RATIO_DIRS[region];

    // b.le (<=): first threshold >= temp selects band; missing temp falls back to room-temp band
    let temp_names: &[&str] = if spec.temp_range.len() == 5 {
        &TEMP_NAMES_6
    } else {
        &TEMP_NAMES_4
    };
    let mut temp_idx = if spec.temp_range.len() == 5 { 4 } else { 2 };
    if let Some(t) = temp_01c {
        temp_idx = temp_names.len() - 1;
        for (j, &thr) in spec.temp_range.iter().enumerate() {
            if t <= thr {
                temp_idx = j;
                break;
            }
        }
    }
    let temp_name = temp_names[temp_idx];

    let table_path = spec.ddrc_dir.join(region_name).join(temp_name);
    let bytes = fs::read(&table_path)
        .map_err(|_| format!("missing table {}/{}", region_name, temp_name))?;
    let rows = parse_ddrc_table(&bytes)?;

    let mut chosen = rows[0];
    for r in &rows {
        let thr = (r.cycle_thr as i64 - cali).max(0);
        if thr <= cc {
            chosen = *r;
        }
    }

    let v0 = chosen.vbat0_mv as i32;
    let v1 = chosen.vbat1_mv as i32;
    // Across all 43 DDRC models, vbat1 spans 2700..3450 mV; accept [2400, 3600] mV.
    if !(2400..=3600).contains(&v1) {
        return Err(format!("result vbat1={} out of [2400,3600]", v1));
    }

    Ok(DdrcEval {
        batt_node: spec.batt_node.clone(),
        ratio,
        region,
        region_name,
        temp_idx,
        temp_name,
        vbat0_mv: v0,
        vbat1_mv: v1,
    })
}

/// Evaluate the vendor DDRC table for given `(counts, cc, cali, temp_01c)` following
/// exact `oplus_chg_v2` driver semantics (both 4-band and 6-band, plus 2..9 vs 20..90 ratio scales).
pub fn eval_ddrc_orig(
    mms_gauge_dt: &Path,
    battery_type: Option<&str>,
    counts: i64,
    cc: i64,
    cali: i64,
    temp_01c: Option<i32>,
) -> Result<DdrcEval, String> {
    let spec = probe_dt_spec(mms_gauge_dt, battery_type)?;
    eval_ddrc_with_spec(&spec, counts, cc, cali, temp_01c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn mk_tmp(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("uvctl_dt_{}_{}", tag, ns));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn be_u32s(vals: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn be_i32s(vals: &[i32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn be_rows(rows: &[(u32, u32, u32, u32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rows.len() * 16);
        for &(a, b, c, d) in rows {
            out.extend_from_slice(&a.to_be_bytes());
            out.extend_from_slice(&b.to_be_bytes());
            out.extend_from_slice(&c.to_be_bytes());
            out.extend_from_slice(&d.to_be_bytes());
        }
        out
    }

    fn build_op13_fixture(root: &Path) {
        let sil = root.join("silicon_p_770");
        let ddrc = sil.join("ddrc_strategy");
        fs::create_dir_all(ddrc.join("strategy_ratio_range_min")).unwrap();
        fs::create_dir_all(ddrc.join("strategy_ratio_range_mid_low")).unwrap();
        fs::create_dir_all(ddrc.join("strategy_ratio_range_mid")).unwrap();
        fs::write(sil.join("deep_spec,uv_thr"), be_u32s(&[2800])).unwrap();
        fs::write(ddrc.join("oplus,ratio_range"), be_u32s(&[20, 30, 50, 70, 90])).unwrap();
        fs::write(ddrc.join("oplus,temp_range"), be_i32s(&[-50, 100, 350])).unwrap();

        fs::write(
            ddrc.join("strategy_ratio_range_min/strategy_temp_normal"),
            be_rows(&[(0, 3100, 3100, 0), (15, 3000, 3060, 1), (500, 3100, 3100, 2)]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_mid_low/strategy_temp_normal"),
            be_rows(&[(0, 3000, 3060, 0), (15, 3000, 3060, 1), (300, 3050, 3100, 2)]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_mid/strategy_temp_normal"),
            be_rows(&[(0, 3000, 3060, 0), (100, 3100, 3150, 1), (300, 3200, 3250, 2)]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_mid/strategy_temp_cold"),
            be_rows(&[(0, 2800, 3000, 0), (300, 2950, 3050, 1)]),
        )
        .unwrap();
        // Top-level decoy table with different values (must be ignored when silicon_p_770 matches!)
        let decoy = root.join("ddrc_strategy");
        fs::create_dir_all(decoy.join("strategy_ratio_range_min")).unwrap();
        fs::write(decoy.join("oplus,ratio_range"), be_u32s(&[20, 30, 50, 70, 90])).unwrap();
        fs::write(decoy.join("oplus,temp_range"), be_i32s(&[-50, 100, 350])).unwrap();
        fs::write(
            decoy.join("strategy_ratio_range_min/strategy_temp_normal"),
            be_rows(&[(0, 3300, 3350, 0)]),
        )
        .unwrap();
    }

    #[test]
    fn op13_mid_and_mid_low_and_negative_temp() {
        let dir = mk_tmp("op13");
        build_op13_fixture(&dir);

        // Fresh spec ignores decoy and takes f0<=15 min (3000/3060)
        let spec = probe_dt_spec(&dir, Some("silicon_p_770")).unwrap();
        assert_eq!(spec.uv_thr_mv, Some(2800));
        assert_eq!(spec.fresh_vbat0_mv, 3000);
        assert_eq!(spec.fresh_vbat1_mv, 3060);
        assert!(!spec.is_top_level);

        // cc=344, ddrc=1758 -> ratio=51 (mid) -> 3200 / 3250
        let ev1 = eval_ddrc_orig(&dir, Some("silicon_p_770"), 1758, 344, 0, Some(280)).unwrap();
        assert_eq!(ev1.region, 3);
        assert_eq!((ev1.vbat0_mv, ev1.vbat1_mv), (3200, 3250));

        // cc=395, ddrc=1964 -> ratio=49 (mid_low) -> 3050 / 3100 (verified live on C17 202!)
        let ev2 = eval_ddrc_orig(&dir, Some("silicon_p_770"), 1964, 395, 0, Some(331)).unwrap();
        assert_eq!(ev2.region, 2);
        assert_eq!((ev2.vbat0_mv, ev2.vbat1_mv), (3050, 3100));

        // Negative temperature -6.0°C (-60 <= -50 -> cold)
        let ev3 = eval_ddrc_orig(&dir, Some("silicon_p_770"), 1758, 344, 0, Some(-60)).unwrap();
        assert_eq!(ev3.temp_idx, 0);
        assert_eq!(ev3.vbat1_mv, 3050);

        // Mismatched battery_type must fail closed
        assert!(eval_ddrc_orig(&dir, Some("other_batt"), 1758, 344, 0, Some(250)).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn six_band_top_level_and_low_voltage_model() {
        let dir = mk_tmp("6band");
        let ddrc = dir.join("ddrc_strategy");
        fs::create_dir_all(ddrc.join("strategy_ratio_range_min")).unwrap();
        fs::create_dir_all(ddrc.join("strategy_ratio_range_high")).unwrap();
        fs::write(dir.join("deep_spec,uv_thr"), be_u32s(&[2500])).unwrap();
        fs::write(ddrc.join("oplus,ratio_range"), be_u32s(&[20, 30, 50, 70, 90])).unwrap();
        fs::write(
            ddrc.join("oplus,temp_range"),
            be_i32s(&[-100, 0, 100, 200, 350]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_min/strategy_temp_4"),
            be_rows(&[(0, 2500, 2700, 0), (500, 2700, 2700, 1)]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_high/strategy_temp_4"),
            be_rows(&[(0, 2700, 2850, 0), (300, 3100, 3100, 1)]),
        )
        .unwrap();

        let spec = probe_dt_spec(&dir, Some("silicon_9000")).unwrap();
        assert!(spec.is_top_level);
        assert_eq!(spec.uv_thr_mv, Some(2500));
        assert_eq!((spec.fresh_vbat0_mv, spec.fresh_vbat1_mv), (2500, 2700));

        // 25.0°C (250): > 200 and <= 350 => temp_idx=4 (strategy_temp_4)
        let ev = eval_ddrc_orig(&dir, Some("silicon_9000"), 1000, 100, 0, Some(250)).unwrap();
        assert_eq!(ev.region, 5);
        assert_eq!(ev.temp_name, "strategy_temp_4");
        assert_eq!((ev.vbat0_mv, ev.vbat1_mv), (2700, 2850));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poison_guards_reject_malformed_tables_and_inputs() {
        assert!(parse_ddrc_table(&[]).is_err());
        assert!(parse_ddrc_table(&[0u8; 12]).is_err());
        assert!(parse_ddrc_table(&be_rows(&[(10, 3000, 3060, 0)])).is_err()); // f0[0] != 0
        assert!(parse_ddrc_table(&be_rows(&[(0, 3000, 3060, 0), (100, 3100, 3150, 1), (50, 3200, 3250, 2)])).is_err()); // descending f0
        assert!(parse_ddrc_table(&be_rows(&[(0, 1500, 3060, 0)])).is_err()); // v0 out of range
        assert!(parse_ddrc_table(&be_rows(&[(0, 3000, 5500, 0)])).is_err()); // v1 out of range

        let dir = mk_tmp("poison");
        build_op13_fixture(&dir);
        // Brand-new 0-cycle phone (counts=0, cc=0) is valid and evaluates to region 0 (min)
        let fresh = eval_ddrc_orig(&dir, Some("silicon_p_770"), 0, 0, 0, Some(250)).unwrap();
        assert_eq!(fresh.region, 0);
        assert_eq!(fresh.vbat1_mv, 3100);
        // Missing temperature falls back to room-temp band (index 2 = strategy_temp_normal)
        let no_temp = eval_ddrc_orig(&dir, Some("silicon_p_770"), 1964, 395, 0, None).unwrap();
        assert_eq!(no_temp.temp_name, "strategy_temp_normal");
        assert_eq!(no_temp.vbat1_mv, 3100);
        // Out-of-bounds counters rejected
        assert!(eval_ddrc_orig(&dir, Some("silicon_p_770"), 1_000_001, 10, 0, Some(250)).is_err());
        assert!(eval_ddrc_orig(&dir, Some("silicon_p_770"), 10, 10, 10_001, Some(250)).is_err());

        // Ambiguous multiple battery_type children without sysfs battery_type must fail closed
        fs::create_dir_all(dir.join("silicon_p_other/ddrc_strategy")).unwrap();
        assert!(probe_dt_spec(&dir, None).is_err());

        // Non-monotonic ratio_range must fail closed
        fs::write(
            dir.join("silicon_p_770/ddrc_strategy/oplus,ratio_range"),
            be_u32s(&[20, 50, 30, 70, 90]),
        )
        .unwrap();
        assert!(probe_dt_spec(&dir, Some("silicon_p_770")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
