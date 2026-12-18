// SPDX-License-Identifier: GPL-2.0-only
// User configuration (`uvctl.conf`) and single-file runtime/hardware state (`state.conf`),
// stored inside `$MODDIR` so over-install upgrades preserve settings and uninstall leaves 0 residue.

use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockMode {
    /// Mode A1 (default): Pure `/proc/oplus-votable` shutdown voltage override. Zero `.ko`, zero gauge chip write.
    ShutdownOnly,
    /// Mode A2: Pure `/proc/oplus-votable` progressive DDRC lock reset to factory 0-cycle `(vbat0_0, vbat1_0)`. Zero `.ko`.
    DdrcZero,
    /// Mode B (opt-in whitelist): `.ko` kprobe + derived `deep_term_volt` gauge chip calibration.
    DeepCalib,
}

impl UnlockMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UnlockMode::ShutdownOnly => "a1",
            UnlockMode::DdrcZero => "a2",
            UnlockMode::DeepCalib => "b",
        }
    }

    pub fn from_str_strict(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "a1" | "shutdown" | "shutdown_only" => Some(UnlockMode::ShutdownOnly),
            "a2" | "ddrc_zero" | "ddrc-zero" => Some(UnlockMode::DdrcZero),
            "b" | "deep" | "deep_calib" | "calib" => Some(UnlockMode::DeepCalib),
            _ => None,
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(UnlockMode::ShutdownOnly)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserConfig {
    pub enabled: bool,
    pub mode: UnlockMode,
    pub target_mv: i32,
    pub real_soc: bool,
    pub no_super_ps: bool,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: UnlockMode::ShutdownOnly,
            target_mv: 2800,
            real_soc: false, // Safe default in Mode A (prevents Android 0% shutdown when chip_soc hits 0)
            no_super_ps: true,
        }
    }
}

impl UserConfig {
    pub fn load(path: &Path, default_target_mv: i32) -> Self {
        let mut cfg = Self {
            target_mv: default_target_mv,
            ..Self::default()
        };
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return cfg,
        };
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "ENABLED" => cfg.enabled = parse_bool(v, cfg.enabled),
                    "MODE" => cfg.mode = UnlockMode::from_str_loose(v),
                    "TARGET_MV" => {
                        if let Ok(n) = v.parse::<i32>() {
                            if (2400..=4500).contains(&n) {
                                cfg.target_mv = n;
                            }
                        }
                    }
                    "REAL_SOC" => cfg.real_soc = parse_bool(v, cfg.real_soc),
                    "NO_SUPER_PS" => cfg.no_super_ps = parse_bool(v, cfg.no_super_ps),
                    _ => {}
                }
            }
        }
        cfg
    }

    pub fn serialize(&self) -> String {
        format!(
            "# uvctl configuration (preserved on over-install, removed on uninstall)\n\
             ENABLED={}\n\
             MODE={}\n\
             TARGET_MV={}\n\
             REAL_SOC={}\n\
             NO_SUPER_PS={}\n",
            if self.enabled { 1 } else { 0 },
            self.mode.as_str(),
            self.target_mv,
            if self.real_soc { 1 } else { 0 },
            if self.no_super_ps { 1 } else { 0 },
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolicyOrigState {
    #[default]
    None,
    Absent,
    Existed,
}

impl PolicyOrigState {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyOrigState::None => "none",
            PolicyOrigState::Absent => "absent",
            PolicyOrigState::Existed => "existed",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "absent" => PolicyOrigState::Absent,
            "existed" => PolicyOrigState::Existed,
            _ => PolicyOrigState::None,
        }
    }
}

/// Consolidated runtime & hardware recovery state (`$MODDIR/state.conf`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeState {
    pub hw_dirty: bool,
    pub hw_orig_mv: i32,
    pub hw_written_mv: i32,
    pub policy_orig: PolicyOrigState,
    pub policy_applied: bool,
    pub active_mode: String,
    pub degraded_reason: String,
    pub boot_route: String,
}

impl RuntimeState {
    pub fn load(path: &Path) -> Self {
        let mut st = Self::default();
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return st,
        };
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "HW_DIRTY" => st.hw_dirty = parse_bool(v, false),
                    "HW_ORIG_MV" => st.hw_orig_mv = v.parse::<i32>().unwrap_or(0),
                    "HW_WRITTEN_MV" => st.hw_written_mv = v.parse::<i32>().unwrap_or(0),
                    "POLICY_ORIG" => st.policy_orig = PolicyOrigState::from_str_loose(v),
                    "POLICY_APPLIED" => st.policy_applied = parse_bool(v, false),
                    "ACTIVE_MODE" => st.active_mode = v.to_string(),
                    "DEGRADED_REASON" => st.degraded_reason = v.to_string(),
                    "BOOT_ROUTE" => st.boot_route = v.to_string(),
                    _ => {}
                }
            }
        }
        st
    }

    pub fn serialize(&self) -> String {
        format!(
            "# uvctl internal state (atomic-written, removed on uninstall)\n\
             HW_DIRTY={}\n\
             HW_ORIG_MV={}\n\
             HW_WRITTEN_MV={}\n\
             POLICY_ORIG={}\n\
             POLICY_APPLIED={}\n\
             ACTIVE_MODE={}\n\
             DEGRADED_REASON={}\n\
             BOOT_ROUTE={}\n",
            if self.hw_dirty { 1 } else { 0 },
            self.hw_orig_mv,
            self.hw_written_mv,
            self.policy_orig.as_str(),
            if self.policy_applied { 1 } else { 0 },
            sanitize_val(&self.active_mode),
            sanitize_val(&self.degraded_reason),
            sanitize_val(&self.boot_route),
        )
    }
}

fn parse_bool(s: &str, default: bool) -> bool {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => true,
        "0" | "false" | "no" | "n" | "off" => false,
        _ => default,
    }
}

fn sanitize_val(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\n' && c != '\r')
        .collect()
}

/// Derive Mode B gauge learning termination voltage `T` from shutdown target `V_s`
/// and device base termination voltage `base_mv` (e.g. 3060 on OnePlus 13).
/// If `base_mv <= 0` or `vs >= base_mv`, returns `vs` unchanged (clamped to [2000, 5000]).
pub fn derive_term_mv(vs: i32, base_mv: i32) -> i32 {
    let t = if base_mv > 0 && vs < base_mv {
        2 * vs - base_mv
    } else {
        vs
    };
    t.clamp(2000, 5000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_term_formula_matches_op13_and_general_devices() {
        assert_eq!(derive_term_mv(2800, 3060), 2540);
        assert_eq!(derive_term_mv(2900, 3060), 2740);
        assert_eq!(derive_term_mv(3060, 3060), 3060);
        assert_eq!(derive_term_mv(3250, 3060), 3250);
        assert_eq!(derive_term_mv(2800, 0), 2800);
        assert_eq!(derive_term_mv(1000, 3060), 2000);
    }

    #[test]
    fn config_and_state_roundtrip() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("uvctl_cfg_rt_{}_{}", std::process::id(), ns));
        let _ = fs::create_dir_all(&dir);
        let cp = dir.join("uvctl.conf");
        let sp = dir.join("state.conf");

        let cfg = UserConfig {
            enabled: true,
            mode: UnlockMode::DdrcZero,
            target_mv: 2750,
            real_soc: false,
            no_super_ps: true,
        };
        fs::write(&cp, cfg.serialize()).unwrap();
        assert_eq!(UserConfig::load(&cp, 2800), cfg);
        assert_eq!(UnlockMode::from_str_strict("a2"), Some(UnlockMode::DdrcZero));
        assert_eq!(UnlockMode::from_str_strict("bogus"), None);

        let st = RuntimeState {
            hw_dirty: true,
            hw_orig_mv: 3100,
            hw_written_mv: 2540,
            policy_orig: PolicyOrigState::Existed,
            policy_applied: true,
            active_mode: "b".to_string(),
            degraded_reason: "ko_err#1".to_string(),
            boot_route: "standard".to_string(),
        };
        fs::write(&sp, st.serialize()).unwrap();
        assert_eq!(RuntimeState::load(&sp), st);

        let _ = fs::remove_dir_all(&dir);
    }
}
