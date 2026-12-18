// SPDX-License-Identifier: GPL-2.0-only
// uvctl: Multi-device OPlus/OnePlus/OPPO/Realme shutdown voltage unlock & DDRC controller.

mod config;
mod device;
mod dt;
mod service;
mod sys;
mod votable;
mod webui;

use std::env;
use std::path::PathBuf;
use std::process;

use sys::SysEnv;

fn resolve_mod_dir() -> PathBuf {
    if let Ok(m) = env::var("MODDIR") {
        if !m.trim().is_empty() {
            return PathBuf::from(m.trim());
        }
    }
    if let Ok(exe) = env::current_exe() {
        // Expect `$MODDIR/bin/uvctl` -> parent().parent() == `$MODDIR`
        if let Some(bin_dir) = exe.parent() {
            if bin_dir.file_name().and_then(|s| s.to_str()) == Some("bin") {
                if let Some(mod_dir) = bin_dir.parent() {
                    return mod_dir.to_path_buf();
                }
            }
            return bin_dir.to_path_buf();
        }
    }
    PathBuf::from("/data/adb/modules/uvctl")
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("help");
    let env = SysEnv::live(resolve_mod_dir());

    match cmd {
        "init-conf" => match service::cmd_init_conf(&env) {
            Ok(msg) => println!("{}", msg),
            Err(e) => {
                eprintln!("uvctl init-conf failed: {}", e);
                process::exit(1);
            }
        },
        "post-fs-data" => {
            if let Err(e) = service::cmd_early_load(&env, "standard") {
                eprintln!("uvctl post-fs-data error: {}", e);
                process::exit(1);
            }
        }
        "late-load" => {
            if let Err(e) = service::cmd_early_load(&env, "late-load") {
                eprintln!("uvctl late-load error: {}", e);
                process::exit(1);
            }
        }
        "service" => {
            let late = env::var("KSU_LATE_LOAD").as_deref() == Ok("1");
            if let Err(e) = service::cmd_apply(&env, !late) {
                eprintln!("uvctl service error: {}", e);
                process::exit(1);
            }
        }
        "apply" => {
            if let Err(e) = service::cmd_apply(&env, false) {
                eprintln!("uvctl apply error: {}", e);
                process::exit(1);
            }
        }
        "restore" => {
            let force = args.get(1).map(|s| s.as_str()) == Some("--force");
            match service::cmd_restore(&env, force) {
                Ok(m) => println!("restored: {}", m),
                Err(e) => {
                    eprintln!("uvctl restore error: {}", e);
                    process::exit(1);
                }
            }
        }
        "uninstall" => match service::cmd_uninstall(&env) {
            Ok(m) => println!("uvctl uninstall: {}", m),
            Err(e) => {
                eprintln!("uvctl uninstall error: {}", e);
                process::exit(1);
            }
        },
        "recon" => {
            print!("{}", device::run_recon(&env));
        }
        "dt-orig" => {
            let dev = device::resolve_device(&env);
            let Some(counts) = sys::read_i64(&env.oplus_common_dir.join("deep_dischg_counts"))
            else {
                eprintln!("dt-orig error: missing deep_dischg_counts sysfs");
                process::exit(1);
            };
            let Some(cc) = sys::read_i64(&env.oplus_batt_dir.join("battery_cc")) else {
                eprintln!("dt-orig error: missing battery_cc sysfs");
                process::exit(1);
            };
            let cali = sys::read_i64(&env.oplus_common_dir.join("deep_dischg_count_cali")).unwrap_or(0);
            let temp = sys::read_battery_temp_01c(&env);
            let res = if let Some(ref spec) = dev.dt_spec {
                dt::eval_ddrc_with_spec(spec, counts, cc, cali, temp)
            } else {
                let btype = sys::read_trimmed(&env.oplus_batt_dir.join("battery_type"));
                dt::eval_ddrc_orig(
                    &env.dt_mms_gauge_dir,
                    btype.as_deref(),
                    counts,
                    cc,
                    cali,
                    temp,
                )
            };
            match res {
                Ok(ev) => println!(
                    "{} (v0={} v1={} ratio={} region={} temp={} dev={})",
                    ev.vbat1_mv, ev.vbat0_mv, ev.vbat1_mv, ev.ratio, ev.region_name, ev.temp_name, dev.model
                ),
                Err(e) => {
                    eprintln!("dt-orig error: {}", e);
                    process::exit(1);
                }
            }
        }
        "webui" => {
            let (rc, out) = webui::handle_webui(&env, &args[1..]);
            print!("{}", out);
            process::exit(rc);
        }
        "version" | "--version" | "-V" => {
            println!("uvctl {}", env!("CARGO_PKG_VERSION"));
        }
        _ => {
            println!(
                "uvctl {} — OPlus shutdown voltage & DDRC controller\n\
                 usage: uvctl <init-conf|post-fs-data|late-load|service|apply|restore|uninstall|recon|dt-orig|webui ...>",
                env!("CARGO_PKG_VERSION")
            );
        }
    }
}
