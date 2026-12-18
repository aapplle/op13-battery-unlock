// SPDX-License-Identifier: GPL-2.0-only
// System I/O primitives: injectable SysEnv, atomic writes, kernel flock guard,
// 512KB rotating logger, real-SOC bind-mount, oplusdevicepolicy toggle, and real-FCC reader.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{PolicyOrigState, RuntimeState};

pub const LOG_MAX_BYTES: u64 = 512 * 1024;
pub const POLICY_KEY: &str = "oplus_diable_super_power_saving_mode";
pub const RESCUE_PENDING_PATH: &str = "/data/adb/.uvctl_pending_restore";
pub const LEGACY_UV2800_MODDIR: &str = "/data/adb/modules/uv2800";
pub const LEGACY_UV2800_ORIG: &str = "/data/adb/uv2800_backup/adsp_orig.txt";

#[cfg(target_os = "linux")]
const LOCK_EX: i32 = 2;
#[cfg(target_os = "linux")]
const LOCK_NB: i32 = 4;

#[cfg(target_os = "linux")]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: isize,
    tm_zone: *const u8,
}

#[cfg(target_os = "linux")]
extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
}

pub fn format_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(target_os = "linux")]
    {
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        };
        let ptr = unsafe { localtime_r(&secs as *const i64, &mut tm as *mut Tm) };
        if !ptr.is_null() {
            return format!(
                "{:02}-{:02} {:02}:{:02}:{:02}",
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec
            );
        }
    }
    format!("t+{}", secs)
}

#[derive(Clone, Debug)]
pub struct SysEnv {
    pub mod_dir: PathBuf,
    pub vot_dir: PathBuf,
    pub dt_mms_gauge_dir: PathBuf,
    pub oplus_batt_dir: PathBuf,
    pub oplus_common_dir: PathBuf,
    pub ps_batt_dir: PathBuf,
    pub ko_param_dir: PathBuf,
    pub oplus_mms_gauge_sysfs: PathBuf,
    pub osrelease_file: PathBuf,
    pub policy_xml: PathBuf,
    pub lock_file: PathBuf,
    pub fcc_cache_file: PathBuf,
    pub model_override: Option<String>,
    pub dry_run: bool,
}

impl SysEnv {
    pub fn live(mod_dir: PathBuf) -> Self {
        Self {
            mod_dir,
            vot_dir: PathBuf::from("/proc/oplus-votable"),
            dt_mms_gauge_dir: PathBuf::from("/sys/firmware/devicetree/base/soc/oplus,mms_gauge"),
            oplus_batt_dir: PathBuf::from("/sys/class/oplus_chg/battery"),
            oplus_common_dir: PathBuf::from("/sys/devices/virtual/oplus_chg/common"),
            ps_batt_dir: PathBuf::from("/sys/class/power_supply/battery"),
            ko_param_dir: PathBuf::from("/sys/module/uvctl/parameters"),
            oplus_mms_gauge_sysfs: PathBuf::from(
                "/sys/devices/platform/soc/soc:oplus,mms_gauge/oplus_mms/gauge",
            ),
            osrelease_file: PathBuf::from("/proc/sys/kernel/osrelease"),
            policy_xml: PathBuf::from("/data/system/oplus_devicepolicy_data_customize.xml"),
            lock_file: PathBuf::from("/dev/.uvctl.lock"),
            fcc_cache_file: PathBuf::from("/dev/.uvctl.fcc_cache"),
            model_override: None,
            dry_run: false,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.mod_dir.join("uvctl.conf")
    }

    pub fn state_file(&self) -> PathBuf {
        self.mod_dir.join("state.conf")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.mod_dir.join("logs")
    }

    pub fn log_file(&self) -> PathBuf {
        self.logs_dir().join("uvctl.log")
    }

    pub fn ko_guard_file(&self) -> PathBuf {
        self.logs_dir().join(".ko_insmod_pending")
    }

    pub fn policy_backup_file(&self) -> PathBuf {
        self.mod_dir.join("devicepolicy.orig.xml")
    }

    pub fn ko_loaded(&self) -> bool {
        self.ko_param_dir.is_dir()
    }
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_i32(path: &Path) -> Option<i32> {
    let s = read_trimmed(path)?;
    s.parse::<i32>().ok()
}

pub fn read_i64(path: &Path) -> Option<i64> {
    let s = read_trimmed(path)?;
    s.parse::<i64>().ok()
}

/// Atomically write content to `path` (`.tmp.<pid>` + `sync_all` + `rename` + `chmod`).
pub fn write_atomic(path: &Path, content: &str, mode: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("mkdir {} failed: {}", parent.display(), e))?;
    }
    let pid = std::process::id();
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("uvctl"),
        pid
    ));
    {
        let mut f = File::create(&tmp)
            .map_err(|e| format!("create {} failed: {}", tmp.display(), e))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("write {} failed: {}", tmp.display(), e))?;
        let _ = f.sync_all();
    }
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {} failed: {}", tmp.display(), path.display(), e)
    })?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Kernel-managed non-blocking `flock` guard (auto-released by OS on exit or crash).
pub struct FlockGuard {
    _file: File,
}

impl FlockGuard {
    pub fn try_acquire(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("open lock {} failed: {}", path.display(), e))?;
        #[cfg(target_os = "linux")]
        {
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc != 0 {
                return Err("busy".to_string());
            }
        }
        Ok(Self { _file: file })
    }

    pub fn acquire_wait(path: &Path, max_wait_ms: u64) -> Result<Self, String> {
        let mut waited = 0u64;
        loop {
            match Self::try_acquire(path) {
                Ok(g) => return Ok(g),
                Err(ref e) if e == "busy" && waited < max_wait_ms => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    waited += 100;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub fn find_cmd(name: &str) -> String {
    for dir in &[
        "/system/bin",
        "/system/xbin",
        "/vendor/bin",
        "/sbin",
        "/data/adb/ksu/bin",
        "/data/adb/magisk",
        "/usr/bin",
        "/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

pub fn getprop(key: &str) -> String {
    Command::new(find_cmd("getprop"))
        .arg(key)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn get_device_model(env: &SysEnv) -> String {
    if let Some(ref m) = env.model_override {
        if !m.trim().is_empty() {
            return m.trim().to_string();
        }
    }
    if let Ok(m) = std::env::var("UVCTL_MODEL") {
        if !m.trim().is_empty() {
            return m.trim().to_string();
        }
    }
    if env.dry_run {
        return "DRYRUN".to_string();
    }
    for k in &["ro.product.model", "ro.product.vendor.model", "ro.product.odm.model"] {
        let v = getprop(k);
        if !v.is_empty() {
            return v;
        }
    }
    String::new()
}

pub fn get_system_version(env: &SysEnv) -> String {
    if env.dry_run {
        return "dry-run".to_string();
    }
    for k in &[
        "ro.build.display.id",
        "ro.build.display.ota",
        "ro.build.version.oplusrom",
    ] {
        let v = getprop(k);
        if !v.is_empty() {
            return v;
        }
    }
    String::new()
}

pub fn append_log(env: &SysEnv, msg: &str, to_kmsg: bool) {
    let log_path = env.log_file();
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= LOG_MAX_BYTES {
            let bak = PathBuf::from(format!("{}.1", log_path.display()));
            let _ = fs::rename(&log_path, bak);
        }
    }
    let line = format!("[{}] uvctl: {}\n", format_timestamp(), msg);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = f.write_all(line.as_bytes());
    }
    if to_kmsg && !env.dry_run {
        if let Ok(mut kf) = OpenOptions::new().write(true).open("/dev/kmsg") {
            let kline = format!("uvctl: {}\n", msg);
            let _ = kf.write_all(kline.as_bytes());
        }
    }
}

pub fn read_battery_voltage_mv(env: &SysEnv) -> Option<i32> {
    let raw = read_i64(&env.ps_batt_dir.join("voltage_now"))?;
    if raw <= 0 {
        return None;
    }
    let mv = if raw > 20_000 { raw / 1000 } else { raw };
    if (2000..=15_000).contains(&mv) {
        Some(mv as i32)
    } else {
        None
    }
}

/// Read battery temperature in 0.1°C units (may be negative).
pub fn read_battery_temp_01c(env: &SysEnv) -> Option<i32> {
    read_i32(&env.ps_batt_dir.join("temp"))
}

pub fn read_real_soc_bind_layers(env: &SysEnv) -> i32 {
    if env.dry_run {
        return 0;
    }
    let count_in = |text: &str| -> i32 {
        text.lines()
            .filter(|l| l.contains("chip_soc") && l.contains("capacity"))
            .count() as i32
    };
    let ns_self = fs::read_link("/proc/self/ns/mnt").ok();
    let ns_init = fs::read_link("/proc/1/ns/mnt").ok();
    if ns_self.is_some() && ns_init.is_some() && ns_self != ns_init {
        if let Ok(out) = Command::new(find_cmd("nsenter"))
            .args(["-t", "1", "-m", "--", "cat", "/proc/self/mountinfo"])
            .output()
        {
            if out.status.success() {
                return count_in(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    fs::read_to_string("/proc/self/mountinfo")
        .map(|s| count_in(&s))
        .unwrap_or(0)
}

pub fn unbind_real_soc(env: &SysEnv) -> i32 {
    if env.dry_run {
        return 0;
    }
    let cap = env.ps_batt_dir.join("capacity");
    let cap_str = cap.to_string_lossy().into_owned();
    let mut removed = 0;

    let nsenter = find_cmd("nsenter");
    for _ in 0..8 {
        let ok = Command::new(&nsenter)
            .args(["-t", "1", "-m", "--", "umount", &cap_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            removed += 1;
        } else {
            break;
        }
    }
    let umount = find_cmd("umount");
    for _ in 0..8 {
        let ok = Command::new(&umount)
            .arg(&cap_str)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            removed += 1;
        } else {
            break;
        }
    }
    // Lazy umount fallback if capacity is temporarily busy (e.g. healthd holding open fd)
    if read_real_soc_bind_layers(env) > 0 {
        let _ = Command::new(&nsenter)
            .args(["-t", "1", "-m", "--", "umount", "-l", &cap_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new(&umount)
            .args(["-l", &cap_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        removed += 1;
    }
    if removed > 0 {
        let _ = fs::write(env.ps_batt_dir.join("uevent"), "change\n");
    }
    removed
}

pub fn bind_real_soc(env: &SysEnv) -> Result<(), String> {
    if env.dry_run {
        return Ok(());
    }
    let cs = env.oplus_batt_dir.join("chip_soc");
    let cap = env.ps_batt_dir.join("capacity");
    if !cs.exists() || !cap.exists() {
        return Err("chip_soc or capacity sysfs node missing".to_string());
    }
    let _ = unbind_real_soc(env);

    let cs_s = cs.to_string_lossy().into_owned();
    let cap_s = cap.to_string_lossy().into_owned();
    let ns_self = fs::read_link("/proc/self/ns/mnt").ok();
    let ns_init = fs::read_link("/proc/1/ns/mnt").ok();
    let in_init_ns = ns_self.is_none() || ns_init.is_none() || ns_self == ns_init;

    let ns_ok = Command::new(find_cmd("nsenter"))
        .args(["-t", "1", "-m", "--", "mount", "--bind", &cs_s, &cap_s])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let ok = if ns_ok {
        true
    } else if in_init_ns {
        Command::new(find_cmd("mount"))
            .args(["--bind", &cs_s, &cap_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    if ok {
        let _ = fs::write(env.ps_batt_dir.join("uevent"), "change\n");
        Ok(())
    } else {
        Err("mount --bind chip_soc -> capacity failed (init mount ns)".to_string())
    }
}

pub fn apply_super_ps_policy(env: &SysEnv, state: &mut RuntimeState) -> Result<(), String> {
    if env.dry_run {
        state.policy_applied = true;
        return Ok(());
    }
    let su = find_cmd("su");
    let probe_cmd = format!("service call oplusdevicepolicy 4 s16 {} i32 1", POLICY_KEY);
    let mut ready = false;
    for _ in 0..25 {
        let out = Command::new(&su)
            .args(["1000", "-c", &probe_cmd])
            .output()
            .ok();
        if let Some(o) = out {
            let txt = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            if txt.contains("Parcel") && !txt.contains("Exception") {
                ready = true;
                break;
            }
            if txt.contains("Transaction too large") {
                return Err("oplusdevicepolicy Transaction too large".to_string());
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    if !ready {
        return Err("oplusdevicepolicy service timeout".to_string());
    }

    // Back up original policy XML before mutating (if not already backed up)
    let mut next_orig = state.policy_orig;
    if !state.policy_applied {
        if env.policy_xml.is_file() {
            let data = fs::read(&env.policy_xml)
                .map_err(|e| format!("read original policy xml failed: {}", e))?;
            if let Some(p) = env.policy_backup_file().parent() {
                let _ = fs::create_dir_all(p);
            }
            fs::write(env.policy_backup_file(), data)
                .map_err(|e| format!("backup policy xml failed: {}", e))?;
            let _ = fs::set_permissions(env.policy_backup_file(), fs::Permissions::from_mode(0o600));
            next_orig = PolicyOrigState::Existed;
        } else {
            next_orig = PolicyOrigState::Absent;
        }
    }

    let set_cmd = format!(
        "service call oplusdevicepolicy 1 s16 {} s16 true i32 1",
        POLICY_KEY
    );
    let out = Command::new(&su)
        .args(["1000", "-c", &set_cmd])
        .output()
        .map_err(|e| format!("oplusdevicepolicy exec failed: {}", e))?;
    let txt = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() && txt.contains("Parcel") && !txt.contains("Exception") {
        state.policy_orig = next_orig;
        state.policy_applied = true;
        Ok(())
    } else {
        Err(format!(
            "oplusdevicepolicy set true failed: {}",
            txt.trim().chars().take(80).collect::<String>()
        ))
    }
}

pub fn restore_super_ps_policy(env: &SysEnv, state: &mut RuntimeState) {
    if env.dry_run {
        state.policy_applied = false;
        state.policy_orig = PolicyOrigState::None;
        return;
    }
    // 1. Ask system_server to clear runtime policy FIRST so it doesn't recreate/overwrite XML afterwards
    let su = find_cmd("su");
    let cmd = format!(
        "service call oplusdevicepolicy 1 s16 {} s16 false i32 1",
        POLICY_KEY
    );
    let _ = Command::new(&su)
        .args(["1000", "-c", &cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    std::thread::sleep(std::time::Duration::from_millis(200));

    // 2. Restore original XML or remove newly-created XML cleanly
    match state.policy_orig {
        PolicyOrigState::Existed => {
            let bak = env.policy_backup_file();
            if bak.is_file() {
                if let Ok(data) = fs::read(&bak) {
                    if fs::write(&env.policy_xml, data).is_ok() {
                        let _ = fs::set_permissions(&env.policy_xml, fs::Permissions::from_mode(0o600));
                        let _ = Command::new(find_cmd("chown"))
                            .args(["system:system", &env.policy_xml.to_string_lossy()])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                        let _ = fs::remove_file(&bak);
                    }
                }
            }
        }
        PolicyOrigState::Absent => {
            let _ = fs::remove_file(&env.policy_xml);
        }
        PolicyOrigState::None => {}
    }
    state.policy_applied = false;
    state.policy_orig = PolicyOrigState::None;
}

pub fn legacy_uv2800_ko_loaded() -> bool {
    Path::new("/sys/module/uv2800").is_dir()
}

/// Read real battery FCC (mAh) with 60s cache in `/dev/.uvctl.fcc_cache`:
/// 1) `dmesg` `bs_update_data fcc=` (C16/C17)
/// 2) `oplus_mms/gauge/{item_id=7,data}` (restoring prior item_id, C15-safe)
/// 3) fallback to `/sys/class/oplus_chg/battery/battery_fcc` (display value)
pub fn read_real_fcc(env: &SysEnv) -> (Option<i32>, &'static str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Some(cached) = read_trimmed(&env.fcc_cache_file) {
        let mut it = cached.split_whitespace();
        if let (Some(v), Some(src), Some(ts)) = (it.next(), it.next(), it.next()) {
            if let (Ok(val), Ok(t)) = (v.parse::<i32>(), ts.parse::<u64>()) {
                if now >= t && now - t < 60 && val > 0 {
                    let s = match src {
                        "bs" => "bs",
                        "mms" => "mms",
                        _ => "display",
                    };
                    return (Some(val), s);
                }
            }
        }
    }

    if !env.dry_run {
        if let Ok(out) = Command::new(find_cmd("dmesg")).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines().rev() {
                    if line.contains("bs_update_data") {
                        if let Some(rest) = line.split("fcc=").nth(1) {
                            let num: String = rest
                                .chars()
                                .take_while(|c| c.is_ascii_digit())
                                .collect();
                            if let Ok(v) = num.parse::<i32>() {
                                if v > 500 {
                                    let _ = write_atomic(
                                        &env.fcc_cache_file,
                                        &format!("{} bs {}\n", v, now),
                                        0o644,
                                    );
                                    return (Some(v), "bs");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let item_id = env.oplus_mms_gauge_sysfs.join("item_id");
    let data = env.oplus_mms_gauge_sysfs.join("data");
    if item_id.exists() && data.exists() {
        let fcc_lock = env.fcc_cache_file.with_extension("lock");
        let _g = FlockGuard::acquire_wait(&fcc_lock, 1_500).ok();
        let orig = read_trimmed(&item_id);
        if fs::write(&item_id, "7\n").is_ok() {
            let raw = read_i32(&data);
            if let Some(ref o) = orig {
                if o != "7" && !o.is_empty() {
                    let _ = fs::write(&item_id, format!("{}\n", o));
                }
            }
            if let Some(v) = raw {
                if v > 500 {
                    let _ = write_atomic(
                        &env.fcc_cache_file,
                        &format!("{} mms {}\n", v, now),
                        0o644,
                    );
                    return (Some(v), "mms");
                }
            }
        }
    }

    if let Some(v) = read_i32(&env.oplus_batt_dir.join("battery_fcc")) {
        if v > 0 {
            let _ = write_atomic(
                &env.fcc_cache_file,
                &format!("{} display {}\n", v, now),
                0o644,
            );
            return (Some(v), "display");
        }
    }
    (None, "none")
}

/// Evaluate live DDRC table using a pre-probed `DtSpec` (avoids rescanning all DT tables).
pub fn eval_live_ddrc(env: &SysEnv, dt_spec: Option<&crate::dt::DtSpec>) -> Option<crate::dt::DdrcEval> {
    let counts = read_i64(&env.oplus_common_dir.join("deep_dischg_counts"))?;
    let cc = read_i64(&env.oplus_batt_dir.join("battery_cc"))?;
    let cali = read_i64(&env.oplus_common_dir.join("deep_dischg_count_cali")).unwrap_or(0);
    let temp = read_battery_temp_01c(env);
    if let Some(spec) = dt_spec {
        crate::dt::eval_ddrc_with_spec(spec, counts, cc, cali, temp).ok()
    } else {
        let btype = read_trimmed(&env.oplus_batt_dir.join("battery_type"));
        crate::dt::eval_ddrc_orig(&env.dt_mms_gauge_dir, btype.as_deref(), counts, cc, cali, temp).ok()
    }
}

/// Trigger `deep_dischg_counts` write-back of its own current value so `kp_ddrc` captures `uv_dev`.
pub fn trigger_ddrc_dev_capture(env: &SysEnv) -> bool {
    if env.dry_run {
        return true;
    }
    let p = env.oplus_common_dir.join("deep_dischg_counts");
    if let Some(cur) = read_i64(&p) {
        return fs::write(&p, format!("{}\n", cur)).is_ok();
    }
    false
}

/// Read hardware `deep_term_volt` via loaded `uvctl.ko` `adsp_read` parameter.
pub fn ko_adsp_read(env: &SysEnv) -> Option<i32> {
    let p = env.ko_param_dir.join("adsp_read");
    if !p.exists() {
        return None;
    }
    fs::write(&p, "1\n").ok()?;
    read_i32(&p).filter(|&v| v > 2000 && v < 5000)
}

/// Write hardware `deep_term_volt` via loaded `uvctl.ko` `adsp_write` parameter and verify readback.
pub fn ko_adsp_write(env: &SysEnv, mv: i32) -> Result<Option<i32>, String> {
    let p = env.ko_param_dir.join("adsp_write");
    if !p.exists() {
        return Err("uvctl.ko adsp_write param unavailable".to_string());
    }
    fs::write(&p, format!("{}\n", mv))
        .map_err(|e| format!("adsp_write {} failed: {}", mv, e))?;
    Ok(ko_adsp_read(env))
}

/// Import any legacy `/data/adb/uv2800_backup/adsp_orig.txt` or rescue file into `state`.
pub fn import_legacy_or_rescue(state: &mut RuntimeState) -> Option<String> {
    let rescue = Path::new(RESCUE_PENDING_PATH);
    if rescue.is_file() {
        if let Some(text) = read_trimmed(rescue) {
            if let Ok(mv) = text.parse::<i32>() {
                if (2400..=4500).contains(&mv) {
                    state.hw_dirty = true;
                    if state.hw_orig_mv <= 0 {
                        state.hw_orig_mv = mv;
                    }
                    return Some(format!("imported rescue pending restore: {} mV", mv));
                }
            }
        }
    }
    let leg = Path::new(LEGACY_UV2800_ORIG);
    if leg.is_file() && state.hw_orig_mv <= 0 {
        if let Some(text) = read_trimmed(leg) {
            if let Ok(mv) = text.parse::<i32>() {
                if (2800..=4500).contains(&mv) {
                    state.hw_orig_mv = mv;
                    return Some(format!("imported legacy uv2800 adsp_orig: {} mV", mv));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tmp(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!(
            "uvctl_sys_{}_{}_{}",
            tag,
            std::process::id(),
            ns
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_atomic_flock_and_display_fcc_cache() {
        let root = mk_tmp("basic");
        let f = root.join("sub/test.conf");
        write_atomic(&f, "A=1\n", 0o600).unwrap();
        assert_eq!(read_trimmed(&f).as_deref(), Some("A=1"));

        let lock_p = root.join("uvctl.lock");
        let g1 = FlockGuard::try_acquire(&lock_p).unwrap();
        assert!(FlockGuard::try_acquire(&lock_p).is_err());
        drop(g1);
        assert!(FlockGuard::try_acquire(&lock_p).is_ok());

        let batt = root.join("batt");
        fs::create_dir_all(&batt).unwrap();
        fs::write(batt.join("battery_fcc"), "5120\n").unwrap();
        let cache = root.join("fcc.cache");
        let env = SysEnv {
            mod_dir: root.join("mod"),
            vot_dir: root.join("vot"),
            dt_mms_gauge_dir: root.join("dt"),
            oplus_batt_dir: batt.clone(),
            oplus_common_dir: root.join("common"),
            ps_batt_dir: root.join("ps"),
            ko_param_dir: root.join("ko"),
            oplus_mms_gauge_sysfs: root.join("mms"),
            osrelease_file: root.join("osrel"),
            policy_xml: root.join("policy.xml"),
            lock_file: lock_p,
            fcc_cache_file: cache.clone(),
            model_override: Some("PJZ110".to_string()),
            dry_run: true,
        };

        assert_eq!(read_real_fcc(&env), (Some(5120), "display"));
        assert!(cache.is_file());
        // Remove source file -> must still serve cached display FCC within 60s
        fs::remove_file(batt.join("battery_fcc")).unwrap();
        assert_eq!(read_real_fcc(&env), (Some(5120), "display"));

        let _ = fs::remove_dir_all(&root);
    }
}
