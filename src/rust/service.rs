// SPDX-License-Identifier: GPL-2.0-only
// Lifecycle orchestration: init-conf, post-fs-data/late-load (.ko crash-loop guard),
// transactional apply/service (Mode A1/A2 pure votable + Mode B optional .ko with graceful
// degradation & immediate rmmod on exit), factory restore, and zero-residue uninstall.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use crate::config::{derive_term_mv, RuntimeState, UnlockMode, UserConfig};
use crate::device::{resolve_device, select_ko_for_kernel, KoSelection, ResolvedDevice};
use crate::sys::{
    append_log, apply_super_ps_policy, bind_real_soc, eval_live_ddrc, find_cmd,
    import_legacy_or_rescue, ko_adsp_read, ko_adsp_write, read_battery_voltage_mv, read_i32,
    read_trimmed, restore_super_ps_policy, trigger_ddrc_dev_capture, unbind_real_soc, write_atomic,
    FlockGuard, SysEnv, RESCUE_PENDING_PATH,
};
use crate::votable::{
    clear_all_voltage_votables, force_clear, force_set, read_status, VOT_GAUGE_SHUTDOWN,
    VOT_GAUGE_TERM, VOT_TARGET_SHUTDOWN, VOT_TARGET_TERM,
};

/// Build crash-guard signature from `(ko_size:ko_mtime:osrelease)`.
pub fn ko_guard_signature(ko_path: &Path, osrel: &str) -> String {
    let meta = fs::metadata(ko_path).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}:{}:{}", len, mtime, osrel.trim())
}

pub fn should_skip_insmod(guard_file: &Path, sig: &str) -> bool {
    if sig.is_empty() {
        return false;
    }
    read_trimmed(guard_file)
        .map(|prev| !prev.is_empty() && prev == sig)
        .unwrap_or(false)
}

/// Generate initial calibrated `uvctl.conf` on fresh install (`customize.sh`).
pub fn cmd_init_conf(env: &SysEnv) -> Result<String, String> {
    let dev = resolve_device(env);
    let cfg = UserConfig {
        enabled: dev.supported,
        mode: UnlockMode::ShutdownOnly, // Unified safe default: Mode A1 (zero .ko, zero chip write)
        target_mv: dev.default_target_mv,
        real_soc: false,
        no_super_ps: true,
    };
    write_atomic(&env.config_file(), &cfg.serialize(), 0o644)?;
    Ok(format!(
        "{} ({}) mode=a1 target={}mV range={}..{} supported={}",
        dev.display_name,
        dev.model,
        cfg.target_mv,
        dev.slider_min_mv,
        dev.slider_max_mv,
        dev.supported
    ))
}

/// Attempt to load `uvctl.ko` ONLY when Mode B is enabled and device is whitelisted.
/// Protected by `.ko_insmod_pending` crash-loop guard (with parent dir fsync) and ELF64 KMI matching.
pub fn try_load_ko_for_mode_b(
    env: &SysEnv,
    dev: &ResolvedDevice,
    wait_secs: u64,
) -> Result<(), String> {
    if env.ko_loaded() {
        return Ok(());
    }
    if !dev.allow_mode_b {
        return Err("device_not_whitelisted_for_mode_b".to_string());
    }
    let ko_path = match select_ko_for_kernel(&env.mod_dir, &dev.osrelease) {
        KoSelection::MatchedKmi { path, kmi } => {
            append_log(env, &format!("matched KMI ko: {} ({})", kmi, path.display()), false);
            path
        }
        KoSelection::LegacyFallback { path } => {
            append_log(env, &format!("fallback single ko: {}", path.display()), false);
            path
        }
        KoSelection::MajorMismatch {
            ko_ver, kernel_ver, ..
        } => {
            return Err(format!("ko_major_mismatch(ko={},kern={})", ko_ver, kernel_ver));
        }
        KoSelection::NoneAvailable { kmi } => {
            return Err(format!(
                "ko_missing_for_kmi({})",
                kmi.unwrap_or_else(|| "unknown".into())
            ));
        }
    };

    let guard_file = env.ko_guard_file();
    let sig = ko_guard_signature(&ko_path, &dev.osrelease);
    if should_skip_insmod(&guard_file, &sig) {
        append_log(
            env,
            &format!("insmod skipped by crash-loop guard ({})", sig),
            true,
        );
        return Err("insmod_crash_guarded".to_string());
    }

    if env.dry_run {
        return Ok(());
    }

    for _ in 0..wait_secs {
        if Path::new("/sys/module/oplus_chg_v2").is_dir() {
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    if !Path::new("/sys/module/oplus_chg_v2").is_dir() {
        return Err("oplus_chg_v2_not_ready".to_string());
    }

    // Write crash-guard BEFORE insmod (+ file & dir fsync); unconditionally clear on return
    let _ = write_atomic(&guard_file, &format!("{}\n", sig), 0o644);
    let status_res = Command::new(find_cmd("insmod"))
        .arg(&ko_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_file(&guard_file);

    let status = status_res.map_err(|e| format!("insmod exec failed: {}", e))?;
    if status.success() && env.ko_loaded() {
        append_log(env, &format!("insmod ok: {}", ko_path.display()), true);
        Ok(())
    } else {
        Err(format!("insmod_failed(rc={:?})", status.code()))
    }
}

pub fn cmd_early_load(env: &SysEnv, route: &str) -> Result<(), String> {
    let _lock = FlockGuard::acquire_wait(&env.lock_file, 10_000)?;
    let dev = resolve_device(env);
    let cfg = UserConfig::load(&env.config_file(), dev.default_target_mv);
    let mut state = RuntimeState::load(&env.state_file());
    state.boot_route = route.to_string();
    if let Some(note) = import_legacy_or_rescue(&mut state) {
        append_log(env, &note, true);
    }

    if cfg.enabled && cfg.mode == UnlockMode::DeepCalib && dev.supported && dev.allow_mode_b {
        // Keep post-fs-data fast (<=4s) so we never block Android boot or hit Magisk's 40s watchdog;
        // if oplus_chg_v2 loads later in `on boot`, `service.sh` will complete loading cleanly.
        let wait_secs = if route == "standard" { 4 } else { 15 };
        if let Err(e) = try_load_ko_for_mode_b(env, &dev, wait_secs) {
            if e == "oplus_chg_v2_not_ready" && route == "standard" {
                append_log(
                    env,
                    "post-fs-data: oplus_chg_v2 not ready yet, deferring .ko load to service stage",
                    false,
                );
            } else {
                append_log(
                    env,
                    &format!("early load skipped/failed: {} (will degrade to Mode A1)", e),
                    true,
                );
                state.degraded_reason = e;
            }
        }
    } else {
        append_log(
            env,
            &format!(
                "early stage ({}): mode={} -> zero .ko load required",
                route,
                cfg.mode.as_str()
            ),
            false,
        );
    }
    let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
    Ok(())
}

/// Evaluate current factory original termination voltage from stored backup or live DTBO.
/// Strictly rejects invalid/zero values (< 2400 mV).
pub fn resolve_factory_orig_mv(
    env: &SysEnv,
    dev: &ResolvedDevice,
    state: &RuntimeState,
) -> Option<i32> {
    let dt_min = dev
        .dt_spec
        .as_ref()
        .map(|s| s.table_min_v1_mv)
        .unwrap_or(2400);
    let floor = if dev.fresh_vbat1_mv >= 2400 {
        dt_min.min(dev.fresh_vbat1_mv)
    } else {
        dt_min
    }
    .max(2400);

    if state.hw_orig_mv >= floor && state.hw_orig_mv <= 4500 {
        return Some(state.hw_orig_mv);
    }
    eval_live_ddrc(env, dev.dt_spec.as_ref())
        .map(|e| e.vbat1_mv)
        .filter(|&v| (2400..=4500).contains(&v))
}

fn check_voltage_safe_for_raise(
    env: &SysEnv,
    target_orig_mv: i32,
    allow_low_volt: bool,
) -> Result<(), String> {
    if allow_low_volt {
        return Ok(());
    }
    if let Some(vnow) = read_battery_voltage_mv(env) {
        if vnow < target_orig_mv + 50 {
            return Err(format!(
                "vbat_too_low_for_hw_restore(now={}mV,need>={}mV)",
                vnow,
                target_orig_mv + 50
            ));
        }
    }
    Ok(())
}

/// Safely write back `orig_mv` to hardware gauge when `state.hw_dirty == true`.
/// Uses `uvctl.ko` `adsp_write` if loaded, or falls back to native `/proc/oplus-votable/GAUGE_TERM_VOLTAGE`.
fn try_restore_hardware_term_volt(
    env: &SysEnv,
    dev: &ResolvedDevice,
    state: &mut RuntimeState,
    allow_low_volt: bool,
) -> Result<bool, String> {
    if !state.hw_dirty {
        return Ok(false);
    }
    let orig = resolve_factory_orig_mv(env, dev, state)
        .ok_or_else(|| "cannot_compute_factory_orig_mv".to_string())?;
    check_voltage_safe_for_raise(env, orig, allow_low_volt)?;

    if env.dry_run {
        state.hw_dirty = false;
        state.hw_written_mv = 0;
        let _ = fs::remove_file(RESCUE_PENDING_PATH);
        return Ok(true);
    }

    // Path 1: uvctl.ko loaded -> disable hooks first, then adsp_write + verify readback
    if env.ko_loaded() {
        fs::write(env.ko_param_dir.join("resume"), "0\n")
            .map_err(|e| format!("ko_resume_disable_failed: {}", e))?;
        if ko_adsp_read(env).is_none() {
            trigger_ddrc_dev_capture(env);
            thread::sleep(Duration::from_millis(400));
        }
        if let Ok(rb) = ko_adsp_write(env, orig) {
            if rb == Some(orig) {
                state.hw_dirty = false;
                state.hw_written_mv = 0;
                let _ = fs::remove_file(RESCUE_PENDING_PATH);
                append_log(env, &format!("hw term_volt restored via ko to {} mV", orig), true);
                return Ok(true);
            }
        }
    }

    // Path 2: Pure userspace native callback via /proc/oplus-votable/GAUGE_TERM_VOLTAGE
    // Only reached when uvctl.ko is absent OR its hooks are already confirmed bypassed via resume=0.
    if env.vot_dir.join(VOT_GAUGE_TERM).is_dir() {
        let applied = force_set(&env.vot_dir, VOT_GAUGE_TERM, orig)?;
        if applied {
            thread::sleep(Duration::from_millis(600));
            force_clear(&env.vot_dir, VOT_GAUGE_TERM)?;
            state.hw_dirty = false;
            state.hw_written_mv = 0;
            let _ = fs::remove_file(RESCUE_PENDING_PATH);
            append_log(
                env,
                &format!("hw term_volt restored via native votable to {} mV", orig),
                true,
            );
            return Ok(true);
        }
    }

    Err("no_hw_restore_channel_available".to_string())
}

fn unload_ko_if_loaded(env: &SysEnv) {
    if !env.ko_loaded() || env.dry_run {
        return;
    }
    // Always bypass kprobes & clear UVCTL votes first (safe even if kernel lacks MODULE_UNLOAD)
    let _ = fs::write(env.ko_param_dir.join("resume"), "0\n");
    let status = Command::new(find_cmd("rmmod"))
        .arg("uvctl")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if status.map(|s| s.success()).unwrap_or(false) && !env.ko_loaded() {
        append_log(env, "rmmod uvctl ok (zero kernel module residue)", true);
    } else if !env.ko_loaded() {
        append_log(env, "uvctl.ko unloaded", true);
    } else {
        append_log(
            env,
            "rmmod uvctl unavailable/busy (hooks bypassed via resume=0)",
            false,
        );
    }
}

fn wait_for_votables(env: &SysEnv, max_secs: u64) {
    if env.dry_run {
        return;
    }
    for _ in 0..max_secs {
        if env.vot_dir.join(VOT_GAUGE_SHUTDOWN).is_dir() {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn require_force_set(env: &SysEnv, name: &str, mv: i32) -> Result<(), String> {
    if force_set(&env.vot_dir, name, mv)? {
        Ok(())
    } else {
        Err(format!("votable_missing({})", name))
    }
}

fn apply_locked(
    env: &SysEnv,
    dev: &ResolvedDevice,
    cfg: &mut UserConfig,
    state: &mut RuntimeState,
    boot_wait: bool,
) -> Result<String, String> {
    if boot_wait {
        wait_for_votables(env, 30);
    }
    if let Some(note) = import_legacy_or_rescue(state) {
        append_log(env, &note, true);
    }

    // Clamp target_mv to device's audited range
    let clamped = cfg.target_mv.clamp(dev.slider_min_mv, dev.slider_max_mv);
    if clamped != cfg.target_mv {
        append_log(
            env,
            &format!(
                "clamped target_mv {} -> {} (device range {}..{})",
                cfg.target_mv, clamped, dev.slider_min_mv, dev.slider_max_mv
            ),
            false,
        );
        cfg.target_mv = clamped;
        let _ = write_atomic(&env.config_file(), &cfg.serialize(), 0o644);
    }

    // Fail-closed for unsupported / non-DDRC devices
    if !dev.supported {
        let _ = clear_all_voltage_votables(&env.vot_dir);
        unload_ko_if_loaded(env);
        state.active_mode = "unsupported".to_string();
        state.degraded_reason = dev.unsupported_reason.clone();
        let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
        append_log(env, &format!("refused apply: {}", dev.unsupported_reason), true);
        return Err(dev.unsupported_reason.clone());
    }

    // Factory / disabled mode
    if !cfg.enabled {
        return apply_factory_locked(env, dev, state, false);
    }

    state.degraded_reason.clear();
    let ko_wait = if boot_wait { 30 } else { 5 };
    let effective_mode = match cfg.mode {
        UnlockMode::DeepCalib => {
            if !dev.allow_mode_b {
                state.degraded_reason = "device_not_whitelisted_for_mode_b".to_string();
                UnlockMode::ShutdownOnly
            } else if let Err(e) = try_load_ko_for_mode_b(env, dev, ko_wait) {
                state.degraded_reason = e;
                UnlockMode::ShutdownOnly
            } else {
                UnlockMode::DeepCalib
            }
        }
        other => other,
    };

    match effective_mode {
        UnlockMode::ShutdownOnly => {
            // If leaving Mode B with dirty gauge chip, verify voltage safety & restore BEFORE unloading .ko
            if state.hw_dirty {
                try_restore_hardware_term_volt(env, dev, state, false)?;
                let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
            }
            // Establish userspace shutdown guard BEFORE unloading .ko so shutdown threshold never spikes upward
            require_force_set(env, VOT_GAUGE_SHUTDOWN, cfg.target_mv)?;
            let _ = force_set(&env.vot_dir, VOT_TARGET_SHUTDOWN, cfg.target_mv);
            unload_ko_if_loaded(env);
            // Strictly release TERM votables (zero gauge chip write in Mode A1!)
            let _ = force_clear(&env.vot_dir, VOT_GAUGE_TERM);
            let _ = force_clear(&env.vot_dir, VOT_TARGET_TERM);
            state.active_mode = "a1".to_string();
            append_log(
                env,
                &format!("Mode A1 applied: shutdown={} mV (zero chip write)", cfg.target_mv),
                true,
            );
        }
        UnlockMode::DdrcZero => {
            if state.hw_dirty {
                try_restore_hardware_term_volt(env, dev, state, false)?;
                let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
            }
            let v0 = dev.fresh_vbat0_mv;
            let v1 = dev.fresh_vbat1_mv;
            require_force_set(env, VOT_GAUGE_SHUTDOWN, v0)?;
            let _ = force_set(&env.vot_dir, VOT_TARGET_SHUTDOWN, v0);
            unload_ko_if_loaded(env);
            require_force_set(env, VOT_GAUGE_TERM, v1)?;
            let _ = force_set(&env.vot_dir, VOT_TARGET_TERM, v1);
            state.active_mode = "a2".to_string();
            append_log(
                env,
                &format!("Mode A2 applied: 0-cycle factory vbat0={} / vbat1={} mV", v0, v1),
                true,
            );
        }
        UnlockMode::DeepCalib => {
            // Clear /proc/oplus-votable force_active first so it does NOT shadow uvctl.ko vote_override!
            let _ = clear_all_voltage_votables(&env.vot_dir);
            let base = dev.derive_base_mv;
            let term = derive_term_mv(cfg.target_mv, base);

            if !env.dry_run {
                fs::write(env.ko_param_dir.join("uv_base_mv"), format!("{}\n", base))
                    .map_err(|e| format!("write uv_base_mv failed: {}", e))?;
                fs::write(
                    env.ko_param_dir.join("uv_target_mv"),
                    format!("{}\n", cfg.target_mv),
                )
                .map_err(|e| format!("write uv_target_mv failed: {}", e))?;
                fs::write(env.ko_param_dir.join("resume"), "1\n")
                    .map_err(|e| format!("write resume=1 failed: {}", e))?;

                // Probe / capture uv_dev
                let mut cur_hw = ko_adsp_read(env);
                if cur_hw.is_none() {
                    trigger_ddrc_dev_capture(env);
                    for _ in 0..8 {
                        thread::sleep(Duration::from_millis(500));
                        cur_hw = ko_adsp_read(env);
                        if cur_hw.is_some() {
                            break;
                        }
                    }
                }
                if let Some(hw) = cur_hw {
                    if state.hw_orig_mv < 2400 {
                        if hw >= dev.fresh_vbat1_mv {
                            state.hw_orig_mv = hw;
                        } else if let Some(dt_orig) = resolve_factory_orig_mv(env, dev, state) {
                            state.hw_orig_mv = dt_orig;
                        }
                        let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
                    }
                    if hw != term {
                        match ko_adsp_write(env, term) {
                            Ok(rb) => {
                                // Kernel write succeeded -> mark hw_dirty & persist immediately (before policy wait)
                                state.hw_dirty = true;
                                state.hw_written_mv = term;
                                let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
                                if rb == Some(term) {
                                    append_log(
                                        env,
                                        &format!("Mode B gauge write: {} -> {} mV (verified)", hw, term),
                                        true,
                                    );
                                } else {
                                    append_log(
                                        env,
                                        &format!("Mode B gauge write {} -> {} mV (readback={:?})", hw, term, rb),
                                        true,
                                    );
                                }
                            }
                            Err(e) => append_log(env, &format!("Mode B gauge write err: {}", e), true),
                        }
                    } else {
                        state.hw_dirty = true;
                        state.hw_written_mv = term;
                        let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
                    }
                } else {
                    append_log(env, "Mode B: uv_dev not captured yet (votable override active)", true);
                }

                let mut ov_ready = false;
                for _ in 0..5 {
                    let _ = fs::write(env.ko_param_dir.join("uv_apply"), "1\n");
                    if read_i32(&env.ko_param_dir.join("uv_apply")) == Some(1) {
                        ov_ready = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(500));
                }
                if !ov_ready {
                    state.degraded_reason = "uv_apply_incomplete".to_string();
                    append_log(env, "Mode B warn: uv_apply did not reach expected votable count", true);
                }
            }
            state.active_mode = "b".to_string();
            append_log(
                env,
                &format!("Mode B applied: V_s={} mV, T={} mV (base={})", cfg.target_mv, term, base),
                true,
            );
        }
    }

    // Sync optional features
    if cfg.real_soc {
        if let Err(e) = bind_real_soc(env) {
            append_log(env, &format!("real_soc bind warn: {}", e), false);
        }
    } else {
        let _ = unbind_real_soc(env);
    }

    if cfg.no_super_ps {
        if let Err(e) = apply_super_ps_policy(env, state) {
            append_log(env, &format!("super_ps policy warn: {}", e), false);
        }
    } else if state.policy_applied {
        restore_super_ps_policy(env, state);
    }

    let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
    Ok(state.active_mode.clone())
}

/// Apply current `uvctl.conf` cleanly and idempotently (called by `service.sh` and CLI `apply`).
pub fn cmd_apply(env: &SysEnv, boot_wait: bool) -> Result<String, String> {
    let _lock = FlockGuard::acquire_wait(&env.lock_file, 35_000)?;
    let dev = resolve_device(env);
    let mut cfg = UserConfig::load(&env.config_file(), dev.default_target_mv);
    let mut state = RuntimeState::load(&env.state_file());
    apply_locked(env, &dev, &mut cfg, &mut state, boot_wait)
}

/// Atomically mutate `uvctl.conf` and apply under a single `FlockGuard` transaction.
/// Rolls back `uvctl.conf` if `apply_locked` fails (e.g. low-voltage Mode B exit guard).
pub fn cmd_update_and_apply<F>(env: &SysEnv, mutate: F) -> Result<String, String>
where
    F: FnOnce(&ResolvedDevice, &mut UserConfig) -> Result<(), String>,
{
    let _lock = FlockGuard::acquire_wait(&env.lock_file, 35_000)?;
    let dev = resolve_device(env);
    let orig_cfg = UserConfig::load(&env.config_file(), dev.default_target_mv);
    let mut cfg = orig_cfg.clone();
    mutate(&dev, &mut cfg)?;
    write_atomic(&env.config_file(), &cfg.serialize(), 0o644)?;

    let mut state = RuntimeState::load(&env.state_file());
    match apply_locked(env, &dev, &mut cfg, &mut state, false) {
        Ok(mode) => Ok(mode),
        Err(e) => {
            if cfg != orig_cfg {
                let _ = write_atomic(&env.config_file(), &orig_cfg.serialize(), 0o644);
            }
            Err(e)
        }
    }
}

fn apply_factory_locked(
    env: &SysEnv,
    dev: &ResolvedDevice,
    state: &mut RuntimeState,
    allow_low_volt: bool,
) -> Result<String, String> {
    if state.hw_dirty {
        try_restore_hardware_term_volt(env, dev, state, allow_low_volt)?;
    } else if state.active_mode == "a2" && !allow_low_volt {
        // Guard releasing Mode A2 GAUGE_TERM_VOLTAGE when factory DDRC target is higher than battery voltage
        let snap = read_status(&env.vot_dir, VOT_GAUGE_TERM);
        let factory_term = snap
            .deep_count_val
            .or_else(|| resolve_factory_orig_mv(env, dev, state))
            .unwrap_or(0);
        if factory_term > dev.fresh_vbat1_mv {
            check_voltage_safe_for_raise(env, factory_term, false)?;
        }
    }
    unload_ko_if_loaded(env);
    let _ = clear_all_voltage_votables(&env.vot_dir);
    let _ = unbind_real_soc(env);
    if state.policy_applied {
        restore_super_ps_policy(env, state);
    }
    state.active_mode = "factory".to_string();
    state.degraded_reason.clear();
    let _ = write_atomic(&env.state_file(), &state.serialize(), 0o644);
    append_log(env, "restored to factory state", true);
    Ok("factory".to_string())
}

pub fn cmd_restore(env: &SysEnv, force_low_volt: bool) -> Result<String, String> {
    let _lock = FlockGuard::acquire_wait(&env.lock_file, 35_000)?;
    let dev = resolve_device(env);
    let mut cfg = UserConfig::load(&env.config_file(), dev.default_target_mv);
    let mut state = RuntimeState::load(&env.state_file());
    if let Some(note) = import_legacy_or_rescue(&mut state) {
        append_log(env, &note, true);
    }
    // Restore hardware & runtime FIRST so a low-voltage rejection never leaves uvctl.conf corrupted
    let res = apply_factory_locked(env, &dev, &mut state, force_low_volt)?;
    cfg.enabled = false;
    cfg.real_soc = false;
    let _ = write_atomic(&env.config_file(), &cfg.serialize(), 0o644);
    Ok(res)
}

/// Zero-residue uninstall:
/// - Releases all `/proc/oplus-votable` forces, unloads `uvctl.ko`, unbinds `real_soc`, restores device policy.
/// - If `hw_dirty=0` (Mode A), leaves 0 files anywhere outside `$MODDIR` (which KSU/Magisk removes).
/// - If `hw_dirty=1` (Mode B), auto-restores hardware `hw_orig_mv` when battery voltage is safe;
///   only if restoration is unsafe/impossible right now does it save a 1-line rescue file.
pub fn cmd_uninstall(env: &SysEnv) -> Result<String, String> {
    let lock = match FlockGuard::acquire_wait(&env.lock_file, 20_000) {
        Ok(g) => Some(g),
        Err(e) => {
            append_log(env, &format!("uninstall lock warn: {} (proceeding best-effort)", e), false);
            None
        }
    };
    let dev = resolve_device(env);
    let mut state = RuntimeState::load(&env.state_file());
    if let Some(note) = import_legacy_or_rescue(&mut state) {
        append_log(env, &note, true);
    }

    let mut hw_msg = "clean".to_string();
    if state.hw_dirty {
        if !env.dry_run && !env.ko_loaded() {
            // Short wait in case uninstall.sh runs very early in post-fs-data before votables mount
            for _ in 0..3 {
                if env.vot_dir.join(VOT_GAUGE_TERM).is_dir() {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
        match try_restore_hardware_term_volt(env, &dev, &mut state, false) {
            Ok(_) => {
                hw_msg = "hw_restored".to_string();
            }
            Err(e) => {
                if let Some(orig) = resolve_factory_orig_mv(env, &dev, &state) {
                    let _ = write_atomic(
                        Path::new(RESCUE_PENDING_PATH),
                        &format!("{}\n", orig),
                        0o644,
                    );
                }
                hw_msg = format!("hw_restore_deferred({})", e);
            }
        }
    }

    unload_ko_if_loaded(env);
    let _ = clear_all_voltage_votables(&env.vot_dir);
    let _ = unbind_real_soc(env);
    if state.policy_applied {
        restore_super_ps_policy(env, &mut state);
    }

    let _ = fs::remove_file(&env.fcc_cache_file);
    let _ = fs::remove_file(env.fcc_cache_file.with_extension("lock"));
    // Drop FlockGuard cleanly without unlinking an active lock inode (tmpfs /dev cleans on reboot)
    drop(lock);
    Ok(hw_msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn mk_env(tag: &str, model: &str) -> SysEnv {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "uvctl_svc_{}_{}_{}",
            tag,
            std::process::id(),
            ns
        ));
        fs::create_dir_all(&root).unwrap();
        let mod_dir = root.join("mod");
        let vot_dir = root.join("vot");
        let dt_dir = root.join("dt/mms_gauge");
        let batt_dir = root.join("batt");
        let ps_dir = root.join("ps");
        let common_dir = root.join("common");
        for d in [&mod_dir, &vot_dir, &dt_dir, &batt_dir, &ps_dir, &common_dir] {
            fs::create_dir_all(d).unwrap();
        }
        for name in &crate::votable::ALL_VOLTAGE_VOTABLES {
            let vd = vot_dir.join(name);
            fs::create_dir_all(&vd).unwrap();
            fs::write(vd.join("force_val"), "0\n").unwrap();
            fs::write(vd.join("force_active"), "0\n").unwrap();
            fs::write(
                vd.join("status"),
                format!("{}: effective=SPEC_VOTER type=Max v=3050\n", name),
            )
            .unwrap();
        }
        let osrel = root.join("osrelease");
        fs::write(&osrel, "6.6.118-android15-8-o-g123456-4k\n").unwrap();
        SysEnv {
            mod_dir,
            vot_dir,
            dt_mms_gauge_dir: dt_dir,
            oplus_batt_dir: batt_dir,
            oplus_common_dir: common_dir,
            ps_batt_dir: ps_dir,
            ko_param_dir: root.join("ko_params"),
            oplus_mms_gauge_sysfs: root.join("mms_sysfs"),
            osrelease_file: osrel,
            policy_xml: root.join("policy.xml"),
            lock_file: root.join("uvctl.lock"),
            fcc_cache_file: root.join("fcc.cache"),
            model_override: Some(model.to_string()),
            dry_run: true,
        }
    }

    #[test]
    fn mode_a1_apply_and_uninstall_zero_residue() {
        let env = mk_env("a1", "PJZ110");

        let init = cmd_init_conf(&env).unwrap();
        assert!(init.contains("mode=a1"));

        let mode = cmd_apply(&env, false).unwrap();
        assert_eq!(mode, "a1");
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_SHUTDOWN).join("force_active")).as_deref(),
            Some("1")
        );
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_SHUTDOWN).join("force_val")).as_deref(),
            Some("2800")
        );
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_TERM).join("force_active")).as_deref(),
            Some("0")
        );

        let st = RuntimeState::load(&env.state_file());
        assert!(!st.hw_dirty);

        let res = cmd_uninstall(&env).unwrap();
        assert_eq!(res, "clean");
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_SHUTDOWN).join("force_active")).as_deref(),
            Some("0")
        );

        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn mode_a2_ddrc_zero_and_mode_b_degradation() {
        let env = mk_env("a2_deg", "PLK110");
        let cfg = UserConfig {
            enabled: true,
            mode: UnlockMode::DdrcZero,
            target_mv: 2750,
            real_soc: false,
            no_super_ps: false,
        };
        write_atomic(&env.config_file(), &cfg.serialize(), 0o644).unwrap();
        assert_eq!(cmd_apply(&env, false).unwrap(), "a2");
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_SHUTDOWN).join("force_val")).as_deref(),
            Some("2750")
        );
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_TERM).join("force_val")).as_deref(),
            Some("2900")
        );

        let cfg_b = UserConfig {
            mode: UnlockMode::DeepCalib,
            ..cfg
        };
        write_atomic(&env.config_file(), &cfg_b.serialize(), 0o644).unwrap();
        assert_eq!(cmd_apply(&env, false).unwrap(), "a1");
        let st = RuntimeState::load(&env.state_file());
        assert_eq!(st.degraded_reason, "device_not_whitelisted_for_mode_b");
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_TERM).join("force_active")).as_deref(),
            Some("0")
        );

        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn low_voltage_blocks_restore_and_preserves_config() {
        let env = mk_env("lowv", "PJZ110");
        let cfg = UserConfig {
            enabled: true,
            mode: UnlockMode::DeepCalib,
            target_mv: 2800,
            real_soc: false,
            no_super_ps: false,
        };
        write_atomic(&env.config_file(), &cfg.serialize(), 0o644).unwrap();
        let st = RuntimeState {
            hw_dirty: true,
            hw_orig_mv: 3100,
            hw_written_mv: 2540,
            active_mode: "b".to_string(),
            ..RuntimeState::default()
        };
        write_atomic(&env.state_file(), &st.serialize(), 0o644).unwrap();
        // Battery at 2950 mV (< 3100 + 50)
        fs::write(env.ps_batt_dir.join("voltage_now"), "2950000\n").unwrap();

        // Both cmd_restore and Mode B -> A1 transaction must fail cleanly and NOT corrupt uvctl.conf
        assert!(cmd_restore(&env, false).is_err());
        let cfg_after = UserConfig::load(&env.config_file(), 2800);
        assert!(cfg_after.enabled);
        assert_eq!(cfg_after.mode, UnlockMode::DeepCalib);

        let switch_res = cmd_update_and_apply(&env, |_dev, c| {
            c.mode = UnlockMode::ShutdownOnly;
            Ok(())
        });
        assert!(switch_res.is_err());
        assert_eq!(
            UserConfig::load(&env.config_file(), 2800).mode,
            UnlockMode::DeepCalib
        );

        // Once charged to 3800 mV, restore succeeds cleanly
        fs::write(env.ps_batt_dir.join("voltage_now"), "3800000\n").unwrap();
        assert_eq!(cmd_restore(&env, false).unwrap(), "factory");
        assert!(!UserConfig::load(&env.config_file(), 2800).enabled);
        assert!(!RuntimeState::load(&env.state_file()).hw_dirty);

        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn resolve_factory_orig_never_accepts_zero() {
        let env = mk_env("zero_orig", "UNLISTED_PHONE");
        let dev = resolve_device(&env);
        assert_eq!(dev.fresh_vbat1_mv, 0);
        let st = RuntimeState {
            hw_dirty: true,
            hw_orig_mv: 0,
            ..RuntimeState::default()
        };
        assert_eq!(resolve_factory_orig_mv(&env, &dev, &st), None);
        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn missing_votable_fails_closed() {
        let env = mk_env("novot", "PJZ110");
        fs::remove_dir_all(&env.vot_dir).unwrap();
        fs::create_dir_all(&env.vot_dir).unwrap();
        let _ = cmd_init_conf(&env);
        assert!(cmd_apply(&env, false).is_err());
        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn non_ddrc_device_fails_closed() {
        let env = mk_env("noddr", "PJD110");
        let _ = cmd_init_conf(&env);
        let cfg = UserConfig {
            enabled: true,
            ..UserConfig::default()
        };
        let _ = write_atomic(&env.config_file(), &cfg.serialize(), 0o644);
        assert!(cmd_apply(&env, false).is_err());
        assert_eq!(
            read_trimmed(&env.vot_dir.join(VOT_GAUGE_SHUTDOWN).join("force_active")).as_deref(),
            Some("0")
        );
        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }
}
