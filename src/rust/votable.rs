// SPDX-License-Identifier: GPL-2.0-only
// Idempotent `/proc/oplus-votable/` voltage override controller.
// Verified on live hardware:
//   1. `votable_force_val_write` only stores `votable->force_val` without firing callback.
//   2. `votable_force_active_write` fires the votable callback (updating `comm+0x76d` / `vbat_uv`
//      or invoking native `oplus_mms_gauge_set_deep_term_volt`).
//   3. `force_active` defaults to mode 0444; chmod 0644 -> write -> chmod 0444 ensures reliability.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::sys::read_trimmed;

pub const VOT_GAUGE_SHUTDOWN: &str = "GAUGE_SHUTDOWN_VOLTAGE";
pub const VOT_TARGET_SHUTDOWN: &str = "TARGET_SHUTDOWN_VOLTAGE";
pub const VOT_GAUGE_TERM: &str = "GAUGE_TERM_VOLTAGE";
pub const VOT_TARGET_TERM: &str = "TARGET_TERM_VOLTAGE";

pub const ALL_VOLTAGE_VOTABLES: [&str; 4] = [
    VOT_GAUGE_SHUTDOWN,
    VOT_TARGET_SHUTDOWN,
    VOT_GAUGE_TERM,
    VOT_TARGET_TERM,
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VotableSnapshot {
    pub name: String,
    pub exists: bool,
    pub force_active: bool,
    pub force_val: i32,
    pub effective_client: String,
    pub effective_val: Option<i32>,
    pub deep_count_val: Option<i32>,
    pub spec_val: Option<i32>,
}

fn chmod_mode(path: &Path, mode: u32) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

fn write_force_active(path: &Path, val: &str) -> Result<(), String> {
    chmod_mode(path, 0o644);
    let res = fs::write(path, format!("{}\n", val))
        .map_err(|e| format!("write {} failed: {}", path.display(), e));
    chmod_mode(path, 0o444);
    res
}

/// Idempotently force a votable to `mv`.
/// Strictly writes `force_val` first, then `force_active=1`, and verifies readback.
pub fn force_set(vot_dir: &Path, name: &str, mv: i32) -> Result<bool, String> {
    let dir = vot_dir.join(name);
    if !dir.is_dir() {
        return Ok(false);
    }
    let fv_path = dir.join("force_val");
    let fa_path = dir.join("force_active");
    if !fv_path.exists() || !fa_path.exists() {
        return Err(format!("missing force_val/force_active in {}", dir.display()));
    }

    let cur_act = read_trimmed(&fa_path).unwrap_or_default();
    let cur_val = read_trimmed(&fv_path).unwrap_or_default();
    let want_val = mv.to_string();
    if cur_act == "1" && cur_val == want_val {
        chmod_mode(&fa_path, 0o444);
        return Ok(true);
    }

    fs::write(&fv_path, format!("{}\n", want_val))
        .map_err(|e| format!("write {} failed: {}", fv_path.display(), e))?;
    write_force_active(&fa_path, "1")?;

    let rb_act = read_trimmed(&fa_path).unwrap_or_default();
    let rb_val = read_trimmed(&fv_path).unwrap_or_default();
    if rb_act != "1" || rb_val != want_val {
        return Err(format!(
            "{} readback mismatch: active={} val={} (want 1/{})",
            name, rb_act, rb_val, want_val
        ));
    }
    Ok(true)
}

/// Idempotently release a forced votable back to vendor voters.
pub fn force_clear(vot_dir: &Path, name: &str) -> Result<bool, String> {
    let dir = vot_dir.join(name);
    if !dir.is_dir() {
        return Ok(false);
    }
    let fv_path = dir.join("force_val");
    let fa_path = dir.join("force_active");
    if !fa_path.exists() {
        return Ok(false);
    }

    let cur_act = read_trimmed(&fa_path).unwrap_or_default();
    let cur_val = read_trimmed(&fv_path).unwrap_or_default();
    if cur_act == "0" && (cur_val.is_empty() || cur_val == "0") {
        chmod_mode(&fa_path, 0o444);
        return Ok(true);
    }

    write_force_active(&fa_path, "0")?;
    if fv_path.exists() {
        let _ = fs::write(&fv_path, "0\n");
    }
    let rb_act = read_trimmed(&fa_path).unwrap_or_default();
    if rb_act != "0" {
        return Err(format!("{} clear readback mismatch: active={}", name, rb_act));
    }
    Ok(true)
}

/// Clear all 4 voltage votables (best-effort; collects any error).
pub fn clear_all_voltage_votables(vot_dir: &Path) -> Vec<String> {
    let mut errs = Vec::new();
    for name in &ALL_VOLTAGE_VOTABLES {
        if let Err(e) = force_clear(vot_dir, name) {
            errs.push(e);
        }
    }
    errs
}

/// Parse `/proc/oplus-votable/<NAME>/status` into structured fields.
pub fn read_status(vot_dir: &Path, name: &str) -> VotableSnapshot {
    let mut snap = VotableSnapshot {
        name: name.to_string(),
        ..Default::default()
    };
    let dir = vot_dir.join(name);
    if !dir.is_dir() {
        return snap;
    }
    snap.exists = true;
    snap.force_active = read_trimmed(&dir.join("force_active")).as_deref() == Some("1");
    snap.force_val = read_trimmed(&dir.join("force_val"))
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);

    if let Ok(text) = fs::read_to_string(dir.join("status")) {
        for line in text.lines() {
            if let Some(rest) = line.split("effective=").nth(1) {
                let mut parts = rest.split_whitespace();
                if let Some(cli) = parts.next() {
                    snap.effective_client = cli.to_string();
                }
                for tok in parts {
                    if let Some(v) = tok.strip_prefix("v=") {
                        if let Ok(n) = v.parse::<i32>() {
                            snap.effective_val = Some(n);
                        }
                    }
                }
            } else {
                let toks: Vec<&str> = line.split_whitespace().collect();
                let is_deep = toks.contains(&"DEEP_COUNT_VOTER:");
                let is_spec = toks.contains(&"SPEC_VOTER:");
                if (is_deep || is_spec) && toks.contains(&"en=1") {
                    for tok in &toks {
                        if let Some(v) = tok.strip_prefix("v=") {
                            if let Ok(n) = v.parse::<i32>() {
                                if is_deep {
                                    snap.deep_count_val = Some(n);
                                }
                                if is_spec {
                                    snap.spec_val = Some(n);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    snap
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn mk_tmp(tag: &str) -> std::path::PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("uvctl_vot_{}_{}", tag, ns));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn force_set_clear_and_parse_status() {
        let root = mk_tmp("basic");
        let gsd = root.join(VOT_GAUGE_SHUTDOWN);
        fs::create_dir_all(&gsd).unwrap();
        fs::write(gsd.join("force_val"), "0\n").unwrap();
        fs::write(gsd.join("force_active"), "0\n").unwrap();
        chmod_mode(&gsd.join("force_active"), 0o444);
        fs::write(
            gsd.join("status"),
            "GAUGE_SHUTDOWN_VOLTAGE: SPEC_VOTER:\t\ten=1 v=2800\n\
             GAUGE_SHUTDOWN_VOLTAGE: DEEP_COUNT_VOTER:\ten=1 v=3050\n\
             GAUGE_SHUTDOWN_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=3050\n",
        )
        .unwrap();

        assert!(force_set(&root, VOT_GAUGE_SHUTDOWN, 2750).unwrap());
        // Mode restored to 0444 after write
        let mode = fs::metadata(gsd.join("force_active")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444);

        let snap = read_status(&root, VOT_GAUGE_SHUTDOWN);
        assert!(snap.exists);
        assert!(snap.force_active);
        assert_eq!(snap.force_val, 2750);
        assert_eq!(snap.effective_client, "DEEP_COUNT_VOTER");
        assert_eq!(snap.effective_val, Some(3050));
        assert_eq!(snap.spec_val, Some(2800));
        assert_eq!(snap.deep_count_val, Some(3050));

        assert!(force_clear(&root, VOT_GAUGE_SHUTDOWN).unwrap());
        let snap2 = read_status(&root, VOT_GAUGE_SHUTDOWN);
        assert!(!snap2.force_active);
        assert_eq!(snap2.force_val, 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_status_ignores_disabled_voters_and_prefix_collisions() {
        let root = mk_tmp("strict_status");
        let gsd = root.join(VOT_GAUGE_SHUTDOWN);
        fs::create_dir_all(&gsd).unwrap();
        fs::write(gsd.join("force_val"), "0\n").unwrap();
        fs::write(gsd.join("force_active"), "0\n").unwrap();
        fs::write(
            gsd.join("status"),
            "GAUGE_SHUTDOWN_VOLTAGE: SPEC_VOTER:\t\ten=1 v=2800\n\
             GAUGE_SHUTDOWN_VOLTAGE: DEEP_SPEC_VOTER:\ten=1 v=3300\n\
             GAUGE_SHUTDOWN_VOLTAGE: DEEP_COUNT_VOTER:\ten=0 v=3250\n\
             GAUGE_SHUTDOWN_VOLTAGE: effective=SPEC_VOTER type=Max v=2800\n",
        )
        .unwrap();

        let snap = read_status(&root, VOT_GAUGE_SHUTDOWN);
        assert_eq!(snap.spec_val, Some(2800));
        assert_eq!(snap.deep_count_val, None); // en=0 ignored
        assert_eq!(snap.effective_val, Some(2800));
        let _ = fs::remove_dir_all(&root);
    }
}
