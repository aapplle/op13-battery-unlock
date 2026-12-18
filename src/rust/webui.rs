// SPDX-License-Identifier: GPL-2.0-only
// WebUI JSON CLI backend (`bin/uvctl webui <subcmd>`), invoked asynchronously via `window.ksu.spawn`.
// Zero external crate dependencies: deterministic hand-escaped JSON serializer + strict input validation.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::config::{derive_term_mv, RuntimeState, UnlockMode, UserConfig};
use crate::device::{resolve_device, run_recon};
use crate::service::{cmd_restore, cmd_update_and_apply};
use crate::sys::{
    eval_live_ddrc, get_system_version, ko_adsp_read, legacy_uv2800_ko_loaded,
    read_battery_temp_01c, read_battery_voltage_mv, read_i32, read_i64, read_real_fcc,
    read_real_soc_bind_layers, read_trimmed, SysEnv, LEGACY_UV2800_MODDIR,
};
use crate::votable::{self, ALL_VOLTAGE_VOTABLES};

fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn opt_i32_json(v: Option<i32>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

fn opt_i64_json(v: Option<i64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

fn read_module_version(mod_dir: &Path) -> String {
    if let Ok(text) = fs::read_to_string(mod_dir.join("module.prop")) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("version=") {
                return v.trim().to_string();
            }
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

fn count_lines_fast(path: &Path) -> usize {
    let Ok(f) = File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::new(f);
    let mut buf = Vec::with_capacity(256);
    let mut lines = 0usize;
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        lines += 1;
        buf.clear();
    }
    lines
}

fn parse_strict_flag(s: &str) -> Result<bool, String> {
    match s.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        other => Err(format!("无效布尔参数: {}", other)),
    }
}

pub fn build_status_json(env: &SysEnv) -> String {
    let dev = resolve_device(env);
    let cfg = UserConfig::load(&env.config_file(), dev.default_target_mv);
    let state = RuntimeState::load(&env.state_file());
    let ver = read_module_version(&env.mod_dir);
    let sys_ver = get_system_version(env);

    let vbat_uv = read_i32(&env.oplus_batt_dir.join("vbat_uv"));
    let vbat_now = read_battery_voltage_mv(env);
    let temp_01c = read_battery_temp_01c(env);
    let ui_soc = read_i32(&env.ps_batt_dir.join("capacity"));
    let chip_soc = read_i32(&env.oplus_batt_dir.join("chip_soc"));
    let rm_mah = read_i32(&env.oplus_batt_dir.join("battery_rm"));
    let (fcc_mah, fcc_src) = read_real_fcc(env);
    let cc = read_i64(&env.oplus_batt_dir.join("battery_cc"));
    let ddrc = read_i64(&env.oplus_common_dir.join("deep_dischg_counts"));
    let btype = read_trimmed(&env.oplus_batt_dir.join("battery_type")).unwrap_or_default();

    let ddrc_eval = eval_live_ddrc(env, dev.dt_spec.as_ref());

    let ko_loaded = env.ko_loaded();
    let hw_term_live = if ko_loaded { ko_adsp_read(env) } else { None };
    let real_soc_layers = read_real_soc_bind_layers(env);
    let derived_term = derive_term_mv(cfg.target_mv, dev.derive_base_mv);
    let legacy_uv2800_present = !env.dry_run && Path::new(LEGACY_UV2800_MODDIR).is_dir();
    let legacy_uv2800_loaded = !env.dry_run && legacy_uv2800_ko_loaded();

    let presets_json = dev
        .quick_presets()
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");

    let mut effective_shutdown_mv: Option<i32> = None;
    let mut vots_json = String::from("[");
    for (idx, name) in ALL_VOLTAGE_VOTABLES.iter().enumerate() {
        let s = votable::read_status(&env.vot_dir, name);
        if *name == votable::VOT_GAUGE_SHUTDOWN {
            effective_shutdown_mv = s.effective_val;
        }
        if idx > 0 {
            vots_json.push(',');
        }
        vots_json.push_str(&format!(
            "{{\"name\":{},\"exists\":{},\"force_active\":{},\"force_val\":{},\"effective_client\":{},\"effective_val\":{},\"deep_count_val\":{},\"spec_val\":{}}}",
            json_esc(&s.name),
            s.exists,
            s.force_active,
            s.force_val,
            json_esc(&s.effective_client),
            opt_i32_json(s.effective_val),
            opt_i32_json(s.deep_count_val),
            opt_i32_json(s.spec_val)
        ));
    }
    vots_json.push(']');

    let log_lines = count_lines_fast(&env.log_file());

    format!(
        "{{\
        \"ok\":true,\
        \"version\":{},\
        \"device\":{{\
            \"model\":{},\"display_name\":{},\"system_version\":{},\"soc\":{},\"kmi\":{},\"osrelease\":{},\
            \"supported\":{},\"unsupported_reason\":{},\"profile_matched\":{},\
            \"lock_class\":{},\"gauge_backend\":{},\"allow_mode_b\":{},\
            \"uv_thr_mv\":{},\"fresh_vbat0_mv\":{},\"fresh_vbat1_mv\":{},\
            \"slider_min_mv\":{},\"slider_max_mv\":{},\"default_target_mv\":{},\"derive_base_mv\":{},\
            \"quick_presets\":[{}]\
        }},\
        \"config\":{{\
            \"enabled\":{},\"mode\":{},\"target_mv\":{},\"derived_term_mv\":{},\"real_soc\":{},\"no_super_ps\":{}\
        }},\
        \"state\":{{\
            \"active_mode\":{},\"degraded_reason\":{},\"boot_route\":{},\
            \"ko_loaded\":{},\"hw_dirty\":{},\"hw_orig_mv\":{},\"hw_written_mv\":{},\"hw_term_live_mv\":{},\
            \"real_soc_bound\":{},\"real_soc_layers\":{},\"policy_applied\":{},\
            \"legacy_uv2800_present\":{},\"legacy_uv2800_loaded\":{},\"log_lines\":{}\
        }},\
        \"battery\":{{\
            \"vbat_uv_mv\":{},\"effective_shutdown_mv\":{},\"vbat_now_mv\":{},\"temp_01c\":{},\
            \"ui_soc\":{},\"chip_soc\":{},\"rm_mah\":{},\"fcc_mah\":{},\"fcc_src\":{},\
            \"cc\":{},\"ddrc_counts\":{},\"battery_type\":{},\
            \"orig_vbat0_mv\":{},\"orig_vbat1_mv\":{}\
        }},\
        \"votables\":{}\
        }}\n",
        json_esc(&ver),
        json_esc(&dev.model),
        json_esc(&dev.display_name),
        json_esc(&sys_ver),
        json_esc(dev.soc_vendor.as_str()),
        json_esc(&dev.kmi_key),
        json_esc(&dev.osrelease),
        dev.supported,
        json_esc(&dev.unsupported_reason),
        dev.profile_matched,
        json_esc(dev.lock_class.as_str()),
        json_esc(dev.gauge_backend.as_str()),
        dev.allow_mode_b,
        dev.uv_thr_mv,
        dev.fresh_vbat0_mv,
        dev.fresh_vbat1_mv,
        dev.slider_min_mv,
        dev.slider_max_mv,
        dev.default_target_mv,
        dev.derive_base_mv,
        presets_json,
        cfg.enabled,
        json_esc(cfg.mode.as_str()),
        cfg.target_mv,
        derived_term,
        cfg.real_soc,
        cfg.no_super_ps,
        json_esc(&state.active_mode),
        json_esc(&state.degraded_reason),
        json_esc(&state.boot_route),
        ko_loaded,
        state.hw_dirty,
        state.hw_orig_mv,
        state.hw_written_mv,
        opt_i32_json(hw_term_live),
        real_soc_layers > 0,
        real_soc_layers,
        state.policy_applied,
        legacy_uv2800_present,
        legacy_uv2800_loaded,
        log_lines,
        opt_i32_json(vbat_uv),
        opt_i32_json(effective_shutdown_mv.or(vbat_uv)),
        opt_i32_json(vbat_now),
        opt_i32_json(temp_01c),
        opt_i32_json(ui_soc),
        opt_i32_json(chip_soc),
        opt_i32_json(rm_mah),
        opt_i32_json(fcc_mah),
        json_esc(fcc_src),
        opt_i64_json(cc),
        opt_i64_json(ddrc),
        json_esc(&btype),
        opt_i32_json(ddrc_eval.as_ref().map(|e| e.vbat0_mv)),
        opt_i32_json(ddrc_eval.as_ref().map(|e| e.vbat1_mv)),
        vots_json,
    )
}

fn json_err(code: &str, msg: &str) -> String {
    format!(
        "{{\"ok\":false,\"code\":{},\"error\":{}}}\n",
        json_esc(code),
        json_esc(msg)
    )
}

fn apply_save_args(env: &SysEnv, args: &[String]) -> (i32, String) {
    // Parse and validate arguments strictly before touching config
    let mode_arg = match args.get(1).map(|s| s.as_str()) {
        None | Some("") | Some("-") => None,
        Some(m) => match UnlockMode::from_str_strict(m) {
            Some(parsed) => Some(parsed),
            None => return (1, json_err("bad_arg", &format!("无效运行模式: {}", m))),
        },
    };
    let mv_arg = match args.get(2).map(|s| s.as_str()) {
        None | Some("") | Some("-") => None,
        Some(v) => match v.parse::<i32>() {
            Ok(n) => Some(n),
            Err(_) => return (1, json_err("bad_arg", &format!("无效电压数值: {}", v))),
        },
    };
    let ps_arg = match args.get(3).map(|s| s.as_str()) {
        None | Some("") | Some("-") => None,
        Some(s) => match parse_strict_flag(s) {
            Ok(b) => Some(b),
            Err(e) => return (1, json_err("bad_arg", &e)),
        },
    };
    let rs_arg = match args.get(4).map(|s| s.as_str()) {
        None | Some("") | Some("-") => None,
        Some(s) => match parse_strict_flag(s) {
            Ok(b) => Some(b),
            Err(e) => return (1, json_err("bad_arg", &e)),
        },
    };

    let res = cmd_update_and_apply(env, |dev, cfg| {
        if let Some(m) = mode_arg {
            cfg.mode = m;
        }
        if cfg.mode != UnlockMode::DdrcZero {
            if let Some(mv) = mv_arg {
                if mv < dev.slider_min_mv || mv > dev.slider_max_mv {
                    return Err(format!(
                        "目标电压 {} mV 超出本机安全范围 {}~{} mV",
                        mv, dev.slider_min_mv, dev.slider_max_mv
                    ));
                }
                cfg.target_mv = mv;
            }
        }
        if let Some(b) = ps_arg {
            cfg.no_super_ps = b;
        }
        if let Some(b) = rs_arg {
            cfg.real_soc = b;
        }
        cfg.enabled = true;
        Ok(())
    });

    match res {
        Ok(_) => (0, build_status_json(env)),
        Err(e) => (1, json_err("apply_failed", &e)),
    }
}

pub fn handle_webui(env: &SysEnv, args: &[String]) -> (i32, String) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => (0, build_status_json(env)),
        "save" | "apply" => apply_save_args(env, args),
        "toggle" => {
            let key = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let val = match args.get(2) {
                Some(s) => match parse_strict_flag(s) {
                    Ok(b) => b,
                    Err(e) => return (1, json_err("bad_arg", &e)),
                },
                None => return (1, json_err("bad_arg", "缺少开关值 (0 或 1)")),
            };
            if key == "enabled" && !val {
                return match cmd_restore(env, false) {
                    Ok(_) => (0, build_status_json(env)),
                    Err(e) => (1, json_err("restore_failed", &e)),
                };
            }
            let res = cmd_update_and_apply(env, |_dev, cfg| match key {
                "enabled" => {
                    cfg.enabled = true;
                    Ok(())
                }
                "real_soc" => {
                    cfg.real_soc = val;
                    Ok(())
                }
                "no_super_ps" => {
                    cfg.no_super_ps = val;
                    Ok(())
                }
                _ => Err(format!("未知开关项: {}", key)),
            });
            match res {
                Ok(_) => (0, build_status_json(env)),
                Err(e) => (1, json_err("apply_failed", &e)),
            }
        }
        "restore" => {
            let force = args.get(1).map(|s| s.as_str()) == Some("force");
            match cmd_restore(env, force) {
                Ok(_) => (0, build_status_json(env)),
                Err(e) => (1, json_err("restore_failed", &e)),
            }
        }
        "recon" => {
            let text = run_recon(env);
            (0, format!("{{\"ok\":true,\"text\":{}}}\n", json_esc(&text)))
        }
        "logs" => {
            let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(120);
            let text = fs::read_to_string(env.log_file()).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(limit);
            let tail = lines[start..].join("\n");
            (0, format!("{{\"ok\":true,\"text\":{}}}\n", json_esc(&tail)))
        }
        "clear-logs" => {
            let _ = fs::remove_file(env.log_file());
            let _ = fs::remove_file(format!("{}.1", env.log_file().display()));
            (0, "{\"ok\":true}\n".to_string())
        }
        _ => (1, json_err("unknown_cmd", sub)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn mk_webui_env(tag: &str, model: &str) -> SysEnv {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "uvctl_webui_{}_{}_{}",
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
        for name in &ALL_VOLTAGE_VOTABLES {
            let vd = vot_dir.join(name);
            fs::create_dir_all(&vd).unwrap();
            fs::write(vd.join("force_val"), "0\n").unwrap();
            fs::write(vd.join("force_active"), "0\n").unwrap();
            fs::write(
                vd.join("status"),
                format!("{}: effective=DEEP_COUNT_VOTER type=Max v=3050\n", name),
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

    fn svec(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn webui_strict_validation_and_save_roundtrip() {
        let env = mk_webui_env("strict", "PJZ110");

        // Reject invalid mode & non-numeric voltage & non-0/1 toggle
        let (rc, out) = handle_webui(&env, &svec(&["save", "invalid_mode", "2800", "1", "0"]));
        assert_eq!(rc, 1);
        assert!(out.contains("\"code\":\"bad_arg\""));

        let (rc, out) = handle_webui(&env, &svec(&["save", "a1", "abc", "1", "0"]));
        assert_eq!(rc, 1);
        assert!(out.contains("\"code\":\"bad_arg\""));

        let (rc, out) = handle_webui(&env, &svec(&["toggle", "enabled", "true"]));
        assert_eq!(rc, 1);
        assert!(out.contains("\"code\":\"bad_arg\""));

        // Out-of-range voltage rejected
        let (rc, out) = handle_webui(&env, &svec(&["save", "a1", "2500", "1", "0"]));
        assert_eq!(rc, 1);
        assert!(out.contains("\"ok\":false"));

        // Valid save Mode A1 & A2
        let (rc, out) = handle_webui(&env, &svec(&["save", "a1", "2900", "1", "0"]));
        assert_eq!(rc, 0);
        assert!(out.contains("\"ok\":true"));
        assert!(out.contains("\"target_mv\":2900"));

        let (rc, out) = handle_webui(&env, &svec(&["save", "a2", "-", "0", "0"]));
        assert_eq!(rc, 0);
        assert!(out.contains("\"active_mode\":\"a2\""));
        assert!(out.contains("\"no_super_ps\":false"));

        let _ = fs::remove_dir_all(env.mod_dir.parent().unwrap());
    }

    #[test]
    fn json_escape_handles_control_and_quotes() {
        assert_eq!(json_esc("a\"b\\c\n\t\x01"), "\"a\\\"b\\\\c\\n\\t\\u0001\"");
    }
}
