// SPDX-License-Identifier: GPL-2.0-only
// Multi-device hardware registry (54 audited OPlus/OnePlus/OPPO/Realme models, 58 SKUs),
// dynamic DTBO range resolver, pure-Rust ELF64 KMI `.ko` router, and read-only `uvctl recon`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::dt::{self, DtSpec};
use crate::sys::{
    get_device_model, get_system_version, getprop, read_battery_temp_01c, read_battery_voltage_mv,
    read_i32, read_i64, read_trimmed, SysEnv,
};
use crate::votable::{self, ALL_VOLTAGE_VOTABLES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocVendor {
    Qcom,
    Mtk,
    Unknown,
}

impl SocVendor {
    pub fn as_str(self) -> &'static str {
        match self {
            SocVendor::Qcom => "qcom",
            SocVendor::Mtk => "mtk",
            SocVendor::Unknown => "unknown",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        let low = s.trim().to_ascii_lowercase();
        if low.is_empty() {
            return SocVendor::Unknown;
        }
        if low == "mtk"
            || low.starts_with("mt6")
            || low.starts_with("mt8")
            || low.contains("mediatek")
            || low.contains("dimensity")
        {
            return SocVendor::Mtk;
        }
        if low == "qcom"
            || low.starts_with("sm")
            || low.starts_with("sdm")
            || low.contains("qualcomm")
            || matches!(
                low.as_str(),
                "pineapple" | "sun" | "canoe" | "art" | "kalama" | "volcano" | "cliffs"
            )
        {
            return SocVendor::Qcom;
        }
        SocVendor::Unknown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaugeBackend {
    QbgAdsp,
    ExtBq27541,
    ExtMpc7022,
    ExtSn28z729,
    ExtSc5891,
    DualExtI2c,
    HybridAdspSc5891,
    None,
    Unknown,
}

impl GaugeBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            GaugeBackend::QbgAdsp => "qbg_adsp",
            GaugeBackend::ExtBq27541 => "ext_bq27541",
            GaugeBackend::ExtMpc7022 => "ext_mpc7022",
            GaugeBackend::ExtSn28z729 => "ext_sn28z729",
            GaugeBackend::ExtSc5891 => "ext_sc5891",
            GaugeBackend::DualExtI2c => "dual_ext_i2c",
            GaugeBackend::HybridAdspSc5891 => "hybrid_adsp_sc5891",
            GaugeBackend::None => "none",
            GaugeBackend::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockClass {
    /// Factory 0-cycle shutdown voltage sits noticeably above cell minimum (e.g. OP13 3.0V vs 2.8V).
    StaticFactoryLock,
    /// Factory 0-cycle starts near cell minimum; DDRC progressively raises shutdown voltage with cycles.
    ProgressiveDdrc,
    /// Non-DDRC (graphite anode or tablet without `ddrc_strategy`): fail-closed reject unlock.
    NoDdrcUnsupported,
}

impl LockClass {
    pub fn as_str(self) -> &'static str {
        match self {
            LockClass::StaticFactoryLock => "static_lock",
            LockClass::ProgressiveDdrc => "progressive_ddrc",
            LockClass::NoDdrcUnsupported => "no_ddrc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    pub model: &'static str,
    pub display_name: &'static str,
    pub soc_vendor: SocVendor,
    pub lock_class: LockClass,
    pub gauge_backend: GaugeBackend,
    pub uv_thr_mv: i32,
    pub fresh_vbat0_mv: i32,
    pub fresh_vbat1_mv: i32,
    pub slider_min_mv: i32,
    pub slider_max_mv: i32,
    pub default_target_mv: i32,
    pub allow_mode_b: bool,
    pub derive_base_mv: i32,
}

macro_rules! p_ddr {
    ($m:expr, $name:expr, $soc:expr, $lc:expr, $gb:expr, uv: $uv:expr, f0: $f0:expr, f1: $f1:expr, smin: $smin:expr, smax: $smax:expr, def: $def:expr, mb: $mb:expr, db: $db:expr) => {
        DeviceProfile {
            model: $m,
            display_name: $name,
            soc_vendor: $soc,
            lock_class: $lc,
            gauge_backend: $gb,
            uv_thr_mv: $uv,
            fresh_vbat0_mv: $f0,
            fresh_vbat1_mv: $f1,
            slider_min_mv: $smin,
            slider_max_mv: $smax,
            default_target_mv: $def,
            allow_mode_b: $mb,
            derive_base_mv: $db,
        }
    };
}

macro_rules! p_noddr {
    ($m:expr, $name:expr, $soc:expr) => {
        DeviceProfile {
            model: $m,
            display_name: $name,
            soc_vendor: $soc,
            lock_class: LockClass::NoDdrcUnsupported,
            gauge_backend: GaugeBackend::None,
            uv_thr_mv: 0,
            fresh_vbat0_mv: 0,
            fresh_vbat1_mv: 0,
            slider_min_mv: 3000,
            slider_max_mv: 3400,
            default_target_mv: 3200,
            allow_mode_b: false,
            derive_base_mv: 0,
        }
    };
}

/// Audited 54 hardware models (58 SKUs) from OPlus 6.1–6.18 ROM corpus (`dtbo.img` + `oplus_chg_v2.ko`).
pub const BUILTIN_PROFILES: &[DeviceProfile] = &[
    // ---- Tier 1: Factory Static Lock (3.0V+ factory floor or static gap over uv_thr) ----
    p_ddr!("PJZ110",  "一加 13",                SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::QbgAdsp,    uv: 2800, f0: 3000, f1: 3060, smin: 2800, smax: 3060, def: 2800, mb: true,  db: 3060),
    p_ddr!("CPH2653", "OnePlus 13 (Global)",    SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::QbgAdsp,    uv: 2800, f0: 3000, f1: 3060, smin: 2800, smax: 3060, def: 2800, mb: true,  db: 3060),
    p_ddr!("CPH2655", "OnePlus 13 (NA)",        SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::QbgAdsp,    uv: 2800, f0: 3000, f1: 3060, smin: 2800, smax: 3060, def: 2800, mb: true,  db: 3060),
    p_ddr!("RMX5010", "真我 GT7 Pro",            SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::QbgAdsp,    uv: 3000, f0: 3000, f1: 3060, smin: 2800, smax: 3060, def: 2800, mb: true,  db: 3060),
    p_ddr!("PKR110",  "一加 Ace 5 Pro",          SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 3000, f0: 3000, f1: 3000, smin: 2800, smax: 3060, def: 2800, mb: false, db: 0),
    p_ddr!("PKX110",  "一加 13T",                SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 3000, f0: 3000, f1: 3000, smin: 2800, smax: 3060, def: 2800, mb: false, db: 0),
    p_ddr!("RMX5090", "真我 GT7 Pro 竞速版",     SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 3000, f0: 3000, f1: 3060, smin: 2800, smax: 3060, def: 2800, mb: false, db: 0),
    p_ddr!("PKJ110",  "OPPO Find X8 Ultra",     SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 2750, f0: 3000, f1: 3040, smin: 2750, smax: 3060, def: 2750, mb: false, db: 0),
    p_ddr!("PKU110",  "OPPO Find X8 Ultra 卫星", SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 2750, f0: 3000, f1: 3040, smin: 2750, smax: 3060, def: 2750, mb: false, db: 0),
    p_ddr!("PKH110",  "OPPO Find N5",           SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::DualExtI2c, uv: 2750, f0: 2900, f1: 3000, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PKH120",  "OPPO Find N5 卫星版",     SocVendor::Qcom, LockClass::StaticFactoryLock, GaugeBackend::DualExtI2c, uv: 2750, f0: 2900, f1: 3000, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),

    // ---- Tier 2: Progressive DDRC Lock — Qualcomm ----
    p_ddr!("PLK110",  "一加 15",                 SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::QbgAdsp,          uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("CPH2745", "OnePlus 15 (Global)",    SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::QbgAdsp,          uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("CPH2747", "OnePlus 15 (NA)",        SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::QbgAdsp,          uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("RMX5200", "真我 GT8 Pro",            SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::QbgAdsp,          uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PLQ110",  "一加 Ace 6",              SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtMpc7022,       uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PLZ110",  "一加 15T",                SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PLP110",  "OPPO Find N6",           SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::DualExtI2c,       uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PLP120",  "OPPO Find N6 卫星版",     SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::DualExtI2c,       uv: 2750, f0: 2750, f1: 2900, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PMA110",  "OPPO Canoe 1S (PMA110)", SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PMA120",  "OPPO Canoe 1S (PMA120)", SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PMS110",  "Oplus Canoe 9000 (PMS)", SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::HybridAdspSc5891, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PYF110",  "Oplus Canoe 9000 (PYF)", SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::HybridAdspSc5891, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PYB110",  "Oplus Art 2S (PYB110)",  SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtMpc7022,       uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PKG110",  "一加 Ace 5",              SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 3000, f0: 3000, f1: 3000, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PJX110",  "一加 Ace 3 Pro",          SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 3000, f0: 3000, f1: 3150, smin: 2800, smax: 3200, def: 3000, mb: false, db: 0),
    p_ddr!("RMX3800", "真我 GT6",                SocVendor::Qcom, LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,       uv: 3000, f0: 3000, f1: 3150, smin: 2800, smax: 3200, def: 3000, mb: false, db: 0),

    // ---- Tier 2: Progressive DDRC Lock — MediaTek Dimensity 9300–9600 ----
    p_ddr!("PKB110",  "OPPO Find X8",           SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PKC110",  "OPPO Find X8 Pro",       SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PKC130",  "OPPO Find X8 Pro 卫星版", SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PKT110",  "OPPO Find X8s",          SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PLB110",  "OPPO Find X8s+",         SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PLC110",  "一加 Ace 5 至尊版",       SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PLF110",  "一加 Ace 5 竞速版",       SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3060, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("RMX6688", "真我 GT7",                SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("OPD2506", "OPPO Pad 5",             SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("OPD2601", "OPPO Pad 6",             SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 3000, f0: 3000, f1: 3050, smin: 2800, smax: 3150, def: 3000, mb: false, db: 0),
    p_ddr!("PLG110",  "OPPO Find X9 Pro",       SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSn28z729, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PLG120",  "OPPO Find X9 Pro 卫星版", SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSn28z729, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PLJ110",  "OPPO Find X9",           SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSn28z729, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PMB110",  "一加 Ace 6 至尊版",       SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSn28z729, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PME110",  "OPPO Find X9s Pro",      SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSn28z729, uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PMG110",  "OPPO K15 Pro+",          SocVendor::Mtk,  LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 2450, f0: 2750, f1: 2750, smin: 2450, smax: 3000, def: 2750, mb: false, db: 0),
    p_ddr!("PNA110",  "OPPO Find X10 E",        SocVendor::Mtk,  LockClass::StaticFactoryLock, GaugeBackend::ExtBq27541, uv: 2450, f0: 2750, f1: 2750, smin: 2450, smax: 3000, def: 2750, mb: false, db: 0),
    p_ddr!("PMH110",  "OPPO K15 Pro",           SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtSc5891,   uv: 2750, f0: 2750, f1: 2750, smin: 2750, smax: 3050, def: 2750, mb: false, db: 0),
    p_ddr!("PMW110",  "OPPO Find X10",          SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),
    p_ddr!("PMX110",  "OPPO Find X10 Pro Max",  SocVendor::Mtk,  LockClass::ProgressiveDdrc, GaugeBackend::ExtBq27541,  uv: 2500, f0: 2500, f1: 2700, smin: 2500, smax: 3000, def: 2500, mb: false, db: 0),

    // ---- Non-DDRC (Graphite Anode / Qcom Tablets): Fail-Closed Unsupported ----
    p_noddr!("PJD110",  "一加 12",              SocVendor::Qcom),
    p_noddr!("PHY110",  "OPPO Find X7 Ultra",   SocVendor::Qcom),
    p_noddr!("PHZ110",  "OPPO Find X7",         SocVendor::Mtk),
    p_noddr!("RMX3888", "真我 GT5 Pro",          SocVendor::Qcom),
    p_noddr!("RMX5060", "真我 Neo7",             SocVendor::Mtk),
    p_noddr!("OPD2401", "一加平板 Pro",          SocVendor::Qcom),
    p_noddr!("OPD2404", "OPPO Pad 3 Pro",       SocVendor::Qcom),
    p_noddr!("OPD2409", "OPPO Pad 4 Pro",       SocVendor::Qcom),
    p_noddr!("OPD2413", "一加平板 2 Pro",        SocVendor::Qcom),
    p_noddr!("OPD2511", "OPPO Pad 5 Pro",       SocVendor::Qcom),
    p_noddr!("OPD2513", "一加平板 3 Pro",        SocVendor::Qcom),
];

#[cfg(test)]
pub fn lookup_profile(model: &str) -> Option<&'static DeviceProfile> {
    lookup_profile_exact_or_delim(model).map(|(p, _)| p)
}

fn lookup_profile_exact_or_delim(model: &str) -> Option<(&'static DeviceProfile, bool)> {
    let up = model.trim().to_ascii_uppercase();
    if up.is_empty() {
        return None;
    }
    // 1. Exact match always takes precedence
    if let Some(p) = BUILTIN_PROFILES.iter().find(|p| up == p.model) {
        return Some((p, true));
    }
    // 2. Prefix match only at non-alphanumeric delimiter boundary (e.g. "PJZ110-CN"), never fuzzy-alnum
    BUILTIN_PROFILES
        .iter()
        .find(|p| {
            up.starts_with(p.model)
                && up[p.model.len()..]
                    .chars()
                    .next()
                    .map(|c| !c.is_ascii_alphanumeric())
                    .unwrap_or(false)
        })
        .map(|p| (p, false))
}

#[derive(Clone, Debug)]
pub struct ResolvedDevice {
    pub model: String,
    pub display_name: String,
    pub soc_vendor: SocVendor,
    pub kmi_key: String,
    pub osrelease: String,
    pub lock_class: LockClass,
    pub gauge_backend: GaugeBackend,
    pub supported: bool,
    pub unsupported_reason: String,
    pub uv_thr_mv: i32,
    pub fresh_vbat0_mv: i32,
    pub fresh_vbat1_mv: i32,
    pub slider_min_mv: i32,
    pub slider_max_mv: i32,
    pub default_target_mv: i32,
    pub allow_mode_b: bool,
    pub derive_base_mv: i32,
    pub dt_spec: Option<DtSpec>,
    pub profile_matched: bool,
}

impl ResolvedDevice {
    pub fn quick_presets(&self) -> Vec<i32> {
        let lo = self.slider_min_mv;
        let hi = self.slider_max_mv;
        let mut pts = vec![lo];
        let mut push_mid = |v: i32| {
            let clamped = (v / 10) * 10;
            if clamped > lo && clamped < hi && !pts.contains(&clamped) {
                pts.push(clamped);
            }
        };
        if self.uv_thr_mv > lo && self.uv_thr_mv < hi {
            push_mid(self.uv_thr_mv);
        }
        let mid = ((lo + hi) / 2 / 50) * 50;
        if mid > lo + 40 && mid < hi - 40 {
            push_mid(mid);
        }
        if self.fresh_vbat0_mv > lo && self.fresh_vbat0_mv < hi {
            push_mid(self.fresh_vbat0_mv);
        }
        pts.sort();
        // Always retain both [lo] and [hi] endpoints; keep at most 2 interior presets (total <= 4)
        if hi > lo {
            if pts.len() > 3 {
                pts.truncate(3);
            }
            if !pts.contains(&hi) {
                pts.push(hi);
            }
        }
        pts
    }
}

pub fn detect_soc_vendor(profile: Option<&DeviceProfile>, dry_run: bool) -> SocVendor {
    if let Some(p) = profile {
        return p.soc_vendor;
    }
    if dry_run {
        return SocVendor::Unknown;
    }
    for k in &["ro.board.platform", "ro.hardware", "ro.soc.manufacturer"] {
        let parsed = SocVendor::from_str_loose(&getprop(k));
        if parsed != SocVendor::Unknown {
            return parsed;
        }
    }
    SocVendor::Unknown
}

pub fn resolve_device(env: &SysEnv) -> ResolvedDevice {
    let model = get_device_model(env);
    let matched = lookup_profile_exact_or_delim(&model);
    let profile = matched.map(|(p, _)| p);
    let exact_match = matched.map(|(_, ex)| ex).unwrap_or(false);
    let soc_vendor = detect_soc_vendor(profile, env.dry_run);
    let osrelease = read_trimmed(&env.osrelease_file).unwrap_or_default();
    let kmi_key = parse_kmi_key(&osrelease).unwrap_or_else(|| "unknown".to_string());
    let btype = read_trimmed(&env.oplus_batt_dir.join("battery_type"));
    let dt_spec = dt::probe_dt_spec(&env.dt_mms_gauge_dir, btype.as_deref()).ok();

    if let Some(p) = profile {
        if p.lock_class == LockClass::NoDdrcUnsupported {
            return ResolvedDevice {
                model: if model.is_empty() { p.model.to_string() } else { model },
                display_name: p.display_name.to_string(),
                soc_vendor,
                kmi_key,
                osrelease,
                lock_class: LockClass::NoDdrcUnsupported,
                gauge_backend: p.gauge_backend,
                supported: false,
                unsupported_reason: format!(
                    "{} ({}) 无硅碳 ddrc_strategy 表，不支持关机电压解容",
                    p.display_name, p.model
                ),
                uv_thr_mv: 0,
                fresh_vbat0_mv: 0,
                fresh_vbat1_mv: 0,
                slider_min_mv: p.slider_min_mv,
                slider_max_mv: p.slider_max_mv,
                default_target_mv: p.default_target_mv,
                allow_mode_b: false,
                derive_base_mv: 0,
                dt_spec,
                profile_matched: true,
            };
        }

        // Prefer live DTBO uv_thr / fresh values when available, bounded by calibrated profile
        let uv_thr = dt_spec.as_ref().and_then(|s| s.uv_thr_mv).unwrap_or(p.uv_thr_mv);
        let f0 = dt_spec.as_ref().map(|s| s.fresh_vbat0_mv).unwrap_or(p.fresh_vbat0_mv);
        let f1 = dt_spec.as_ref().map(|s| s.fresh_vbat1_mv).unwrap_or(p.fresh_vbat1_mv);
        let allow_b = p.allow_mode_b && exact_match;
        let derive_base = if allow_b {
            if (2700..=3300).contains(&f1) {
                f1
            } else {
                p.derive_base_mv
            }
        } else {
            0
        };
        return ResolvedDevice {
            model: if model.is_empty() { p.model.to_string() } else { model },
            display_name: p.display_name.to_string(),
            soc_vendor,
            kmi_key,
            osrelease,
            lock_class: p.lock_class,
            gauge_backend: p.gauge_backend,
            supported: true,
            unsupported_reason: String::new(),
            uv_thr_mv: uv_thr,
            fresh_vbat0_mv: f0,
            fresh_vbat1_mv: f1,
            slider_min_mv: p.slider_min_mv,
            slider_max_mv: p.slider_max_mv.max(f1),
            default_target_mv: p.default_target_mv.clamp(p.slider_min_mv, p.slider_max_mv.max(f1)),
            allow_mode_b: allow_b,
            derive_base_mv: derive_base,
            dt_spec,
            profile_matched: true,
        };
    }

    // Unlisted device: auto-detect from live DTBO & votables (Mode A only, fail-closed if no ddrc_strategy)
    if let Some(spec) = dt_spec {
        let uv_thr = spec.uv_thr_mv.unwrap_or(spec.fresh_vbat0_mv);
        let smin = uv_thr.clamp(2450, 3100);
        let smax = spec.fresh_vbat1_mv.max(smin + 100).clamp(smin, 3300);
        let def = spec.fresh_vbat0_mv.clamp(smin, smax);
        let lc = if spec.fresh_vbat0_mv > uv_thr + 50 {
            LockClass::StaticFactoryLock
        } else {
            LockClass::ProgressiveDdrc
        };
        let disp = if model.is_empty() {
            "未收录欧加机型 (自动探测)".to_string()
        } else {
            format!("{} (自动探测)", model)
        };
        return ResolvedDevice {
            model,
            display_name: disp,
            soc_vendor,
            kmi_key,
            osrelease,
            lock_class: lc,
            gauge_backend: GaugeBackend::Unknown,
            supported: true,
            unsupported_reason: String::new(),
            uv_thr_mv: uv_thr,
            fresh_vbat0_mv: spec.fresh_vbat0_mv,
            fresh_vbat1_mv: spec.fresh_vbat1_mv,
            slider_min_mv: smin,
            slider_max_mv: smax,
            default_target_mv: def,
            allow_mode_b: false, // Never write gauge chip on unlisted devices
            derive_base_mv: 0,
            dt_spec: Some(spec),
            profile_matched: false,
        };
    }

    // No profile and no ddrc_strategy -> fail-closed
    let has_vot = env.vot_dir.join(votable::VOT_GAUGE_SHUTDOWN).is_dir();
    ResolvedDevice {
        model: if model.is_empty() { "unknown".to_string() } else { model },
        display_name: "未识别设备".to_string(),
        soc_vendor,
        kmi_key,
        osrelease,
        lock_class: LockClass::NoDdrcUnsupported,
        gauge_backend: GaugeBackend::Unknown,
        supported: false,
        unsupported_reason: if has_vot {
            "设备树未检测到 ddrc_strategy 硅碳降压表，出于电芯安全已禁止启用".to_string()
        } else {
            "未检测到 /proc/oplus-votable/GAUGE_SHUTDOWN_VOLTAGE，非兼容欧加充电栈".to_string()
        },
        uv_thr_mv: 0,
        fresh_vbat0_mv: 0,
        fresh_vbat1_mv: 0,
        slider_min_mv: 2800,
        slider_max_mv: 3060,
        default_target_mv: 2800,
        allow_mode_b: false,
        derive_base_mv: 0,
        dt_spec: None,
        profile_matched: false,
    }
}

// ============================================================================
// Pure-Rust GKI KMI key parser & ELF64 `.ko` inspector (zero unsafe)
// ============================================================================

pub fn parse_kmi_key(osrelease: &str) -> Option<String> {
    let rel = osrelease.trim();
    if rel.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rel.split('-').collect();
    let ver_parts: Vec<&str> = parts.first()?.split('.').collect();
    if ver_parts.len() < 2 {
        return None;
    }
    let major: u32 = ver_parts[0].parse().ok()?;
    let minor: u32 = ver_parts[1].parse().ok()?;
    let page = if rel.ends_with("-16k") || rel.contains("-16k-") {
        "16k"
    } else {
        "4k"
    };
    for i in 1..parts.len() {
        if let Some(rest) = parts[i].strip_prefix("android") {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                if let Some(gen_tok) = parts.get(i + 1) {
                    if !gen_tok.is_empty() && gen_tok.bytes().all(|b| b.is_ascii_digit()) {
                        return Some(format!(
                            "{}.{}-{}-{}-{}",
                            major, minor, parts[i], gen_tok, page
                        ));
                    }
                }
            }
        }
    }
    None
}

pub fn parse_kernel_major_minor(s: &str) -> Option<(u32, u32)> {
    let first = s.trim().split([' ', '-']).next()?;
    let mut it = first.split('.');
    let maj: u32 = it.next()?.parse().ok()?;
    let min: u32 = it.next()?.parse().ok()?;
    Some((maj, min))
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let b: [u8; 2] = data.get(off..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let b: [u8; 4] = data.get(off..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let b: [u8; 8] = data.get(off..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(b))
}

fn cstr_at(blob: &[u8], off: usize) -> Option<&str> {
    let slice = blob.get(off..)?;
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..end]).ok()
}

pub fn find_elf64_section<'a>(data: &'a [u8], target: &str) -> Option<&'a [u8]> {
    if data.len() < 64 || &data[0..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return None;
    }
    let e_shoff = usize::try_from(read_u64_le(data, 0x28)?).ok()?;
    let e_shentsize = read_u16_le(data, 0x3A)? as usize;
    let e_shnum = read_u16_le(data, 0x3C)? as usize;
    let e_shstrndx = read_u16_le(data, 0x3E)? as usize;
    if e_shentsize < 64 || e_shnum == 0 || e_shstrndx >= e_shnum {
        return None;
    }
    let shstr_hdr = e_shoff.checked_add(e_shstrndx.checked_mul(e_shentsize)?)?;
    let shstr_off = usize::try_from(read_u64_le(data, shstr_hdr.checked_add(0x18)?)?).ok()?;
    let shstr_sz = usize::try_from(read_u64_le(data, shstr_hdr.checked_add(0x20)?)?).ok()?;
    let shstr = data.get(shstr_off..shstr_off.checked_add(shstr_sz)?)?;
    for i in 0..e_shnum {
        let hdr = e_shoff.checked_add(i.checked_mul(e_shentsize)?)?;
        let sh_name = read_u32_le(data, hdr)? as usize;
        if cstr_at(shstr, sh_name) == Some(target) {
            let off = usize::try_from(read_u64_le(data, hdr.checked_add(0x18)?)?).ok()?;
            let sz = usize::try_from(read_u64_le(data, hdr.checked_add(0x20)?)?).ok()?;
            return data.get(off..off.checked_add(sz)?);
        }
    }
    None
}

pub fn read_ko_vermagic(ko_path: &Path) -> Option<String> {
    let data = fs::read(ko_path).ok()?;
    let sec = find_elf64_section(&data, ".modinfo")?;
    for ent in sec.split(|&b| b == 0) {
        if let Some(rest) = ent.strip_prefix(b"vermagic=") {
            return Some(String::from_utf8_lossy(rest).into_owned());
        }
    }
    None
}

pub fn parse_ko_modversions(data: &[u8]) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    if let Some(sec) = find_elf64_section(data, "__versions") {
        let mut off = 0usize;
        while off + 64 <= sec.len() {
            if let Some(crc64) = read_u64_le(sec, off) {
                let nb = &sec[off + 8..off + 64];
                let end = nb.iter().position(|&b| b == 0).unwrap_or(nb.len());
                if let Ok(name) = std::str::from_utf8(&nb[..end]) {
                    if !name.is_empty() && crc64 != 0 {
                        out.push((name.to_string(), (crc64 & 0xffff_ffff) as u32));
                    }
                }
            }
            off += 64;
        }
    }
    if let (Some(crcs), Some(names)) = (
        find_elf64_section(data, "__version_ext_crcs"),
        find_elf64_section(data, "__version_ext_names"),
    ) {
        let mut idx = 0usize;
        for nb in names.split(|&b| b == 0) {
            if nb.is_empty() {
                continue;
            }
            if let Some(crc) = idx.checked_mul(4).and_then(|o| read_u32_le(crcs, o)) {
                if let Ok(name) = std::str::from_utf8(nb) {
                    if crc != 0 {
                        out.push((name.to_string(), crc));
                    }
                }
            }
            idx += 1;
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KoSelection {
    MatchedKmi { path: PathBuf, kmi: String },
    LegacyFallback { path: PathBuf },
    MajorMismatch { path: PathBuf, ko_ver: String, kernel_ver: String },
    NoneAvailable { kmi: Option<String> },
}

pub fn select_ko_for_kernel(mod_dir: &Path, osrelease: &str) -> KoSelection {
    let kmi = parse_kmi_key(osrelease);
    if let Some(ref k) = kmi {
        let cand = mod_dir.join("bin/ko").join(format!("{}.ko", k));
        if cand.is_file() {
            return KoSelection::MatchedKmi {
                path: cand,
                kmi: k.clone(),
            };
        }
    }
    for rel in &["bin/uvctl.ko", "uvctl.ko"] {
        let legacy = mod_dir.join(rel);
        if legacy.is_file() {
            if let (Some(vm), Some(kmm)) = (
                read_ko_vermagic(&legacy),
                parse_kernel_major_minor(osrelease),
            ) {
                if let Some(cmm) = parse_kernel_major_minor(&vm) {
                    if cmm != kmm {
                        return KoSelection::MajorMismatch {
                            path: legacy,
                            ko_ver: format!("{}.{}", cmm.0, cmm.1),
                            kernel_ver: format!("{}.{}", kmm.0, kmm.1),
                        };
                    }
                }
            }
            return KoSelection::LegacyFallback { path: legacy };
        }
    }
    KoSelection::NoneAvailable { kmi }
}

pub const REQUIRED_GKI_SYMS: &[&str] = &[
    "module_layout",
    "_printk",
    "register_kprobe",
    "unregister_kprobe",
    "__stack_chk_fail",
    "kstrtoint",
    "memcpy",
    "param_ops_int",
    "param_ops_bool",
];

/// Read-only sanitized device & driver reconnaissance report (`uvctl recon`).
pub fn run_recon(env: &SysEnv) -> String {
    let dev = resolve_device(env);
    let sys_ver = get_system_version(env);
    let btype = read_trimmed(&env.oplus_batt_dir.join("battery_type")).unwrap_or_else(|| "NA".into());
    let vbat_uv = read_i32(&env.oplus_batt_dir.join("vbat_uv"));
    let vnow = read_battery_voltage_mv(env);
    let temp = read_battery_temp_01c(env);
    let cc = read_i64(&env.oplus_batt_dir.join("battery_cc"));
    let ddrc = read_i64(&env.oplus_common_dir.join("deep_dischg_counts"));
    let cali = read_i64(&env.oplus_common_dir.join("deep_dischg_count_cali")).unwrap_or(0);

    let mut out = String::new();
    out.push_str("=== uvctl recon (read-only sanitized) ===\n");
    out.push_str(&format!(
        "model={} display={} soc={} profile_matched={}\n",
        dev.model, dev.display_name, dev.soc_vendor.as_str(), dev.profile_matched
    ));
    out.push_str(&format!("system={}\n", sys_ver));
    out.push_str(&format!("osrelease={}\nkmi={}\n", dev.osrelease, dev.kmi_key));
    out.push_str(&format!(
        "supported={} lock_class={} gauge_backend={} allow_mode_b={}\n",
        dev.supported,
        dev.lock_class.as_str(),
        dev.gauge_backend.as_str(),
        dev.allow_mode_b
    ));
    if !dev.unsupported_reason.is_empty() {
        out.push_str(&format!("unsupported_reason={}\n", dev.unsupported_reason));
    }
    out.push_str(&format!(
        "range={}..{} default={} uv_thr={} fresh_v0={} fresh_v1={} derive_base={}\n",
        dev.slider_min_mv,
        dev.slider_max_mv,
        dev.default_target_mv,
        dev.uv_thr_mv,
        dev.fresh_vbat0_mv,
        dev.fresh_vbat1_mv,
        dev.derive_base_mv
    ));
    out.push_str(&format!(
        "battery_type={} vbat_uv={:?} vbat_now={:?} temp_01c={:?} cc={:?} ddrc={:?} cali={}\n",
        btype, vbat_uv, vnow, temp, cc, ddrc, cali
    ));

    if let Some(ref spec) = dev.dt_spec {
        out.push_str(&format!(
            "dt_ddrc={} top_level={} dual={} temp_bands={} ratio_range={:?} temp_range={:?} v1_span={}..{}\n",
            spec.ddrc_dir.display(),
            spec.is_top_level,
            spec.dual_ddrc,
            spec.temp_range.len() + 1,
            spec.ratio_range,
            spec.temp_range,
            spec.table_min_v1_mv,
            spec.table_max_v1_mv
        ));
        if let (Some(c), Some(n)) = (ddrc, cc) {
            match dt::eval_ddrc_with_spec(spec, c, n, cali, temp) {
                Ok(ev) => out.push_str(&format!(
                    "ddrc_eval: ratio={} region={}({}) temp={}({}) -> orig_v0={} orig_v1={}\n",
                    ev.ratio, ev.region, ev.region_name, ev.temp_idx, ev.temp_name, ev.vbat0_mv, ev.vbat1_mv
                )),
                Err(e) => out.push_str(&format!("ddrc_eval_err={}\n", e)),
            }
        }
    } else {
        out.push_str("dt_ddrc=MISSING\n");
    }

    out.push_str("votables:\n");
    for name in &ALL_VOLTAGE_VOTABLES {
        let s = votable::read_status(&env.vot_dir, name);
        out.push_str(&format!(
            "  {}: exists={} force={}/{} eff={}({:?}) deep={:?} spec={:?}\n",
            s.name, s.exists, s.force_active as u8, s.force_val,
            s.effective_client, s.effective_val, s.deep_count_val, s.spec_val
        ));
    }

    // Scan vendor/system dlkm for module_layout & GKI symbol CRCs (skipped in dry_run, capped for speed)
    let mut crcs: BTreeMap<String, u32> = BTreeMap::new();
    let mut vdlkm_vm: Option<String> = None;
    if !env.dry_run {
        for dir in &[
            "/vendor_dlkm/lib/modules",
            "/system_dlkm/lib/modules",
            "/vendor/lib/modules",
        ] {
            if let Ok(rd) = fs::read_dir(dir) {
                for ent in rd.flatten().take(24) {
                    if crcs.len() >= REQUIRED_GKI_SYMS.len() {
                        break;
                    }
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) != Some("ko") {
                        continue;
                    }
                    if let Ok(m) = fs::metadata(&p) {
                        if m.len() > 16 * 1024 * 1024 {
                            continue;
                        }
                    }
                    if let Ok(data) = fs::read(&p) {
                        if vdlkm_vm.is_none() {
                            if let Some(sec) = find_elf64_section(&data, ".modinfo") {
                                for e in sec.split(|&b| b == 0) {
                                    if let Some(r) = e.strip_prefix(b"vermagic=") {
                                        vdlkm_vm = Some(String::from_utf8_lossy(r).into_owned());
                                        break;
                                    }
                                }
                            }
                        }
                        for (sym, crc) in parse_ko_modversions(&data) {
                            if REQUIRED_GKI_SYMS.contains(&sym.as_str()) {
                                crcs.entry(sym).or_insert(crc);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(vm) = vdlkm_vm {
        out.push_str(&format!("vendor_vermagic={}\n", vm));
    }
    if !crcs.is_empty() {
        out.push_str("gki_crcs:\n");
        for (k, v) in &crcs {
            out.push_str(&format!("  0x{:08x}  {}\n", v, k));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kmi_key_parsing() {
        assert_eq!(
            parse_kmi_key("6.6.118-android15-8-gb1422e39c313-abogki552867473-4k").as_deref(),
            Some("6.6-android15-8-4k")
        );
        assert_eq!(
            parse_kmi_key("6.12.69-android16-6-o-gd49c9d7602d2-4k").as_deref(),
            Some("6.12-android16-6-4k")
        );
        assert_eq!(
            parse_kmi_key("6.18.21-android17-5-gf957accaf563-4k").as_deref(),
            Some("6.18-android17-5-4k")
        );
        assert_eq!(
            parse_kmi_key("6.1.157-android14-11-o-g123456").as_deref(),
            Some("6.1-android14-11-4k")
        );
    }

    #[test]
    fn profile_lookup_and_fail_closed_non_ddrc() {
        let op13 = lookup_profile("PJZ110").unwrap();
        assert_eq!(op13.lock_class, LockClass::StaticFactoryLock);
        assert!(op13.allow_mode_b);
        assert_eq!(op13.uv_thr_mv, 2800);

        let op15 = lookup_profile("PLK110").unwrap();
        assert_eq!(op15.lock_class, LockClass::ProgressiveDdrc);
        assert!(!op15.allow_mode_b);
        assert_eq!(op15.slider_min_mv, 2750);

        let fx9p = lookup_profile("PLG110").unwrap();
        assert_eq!(fx9p.soc_vendor, SocVendor::Mtk);
        assert_eq!(fx9p.slider_min_mv, 2500);

        let op12 = lookup_profile("PJD110").unwrap();
        assert_eq!(op12.lock_class, LockClass::NoDdrcUnsupported);
        assert!(!op12.allow_mode_b);
    }

    #[test]
    fn all_builtin_profiles_have_valid_ranges() {
        assert_eq!(BUILTIN_PROFILES.len(), 58);
        let mut mode_b_models = Vec::new();
        for p in BUILTIN_PROFILES {
            if p.allow_mode_b {
                assert_eq!(p.gauge_backend, GaugeBackend::QbgAdsp, "{}", p.model);
                assert_eq!(p.lock_class, LockClass::StaticFactoryLock, "{}", p.model);
                mode_b_models.push(p.model);
            }
            if p.lock_class != LockClass::NoDdrcUnsupported {
                assert!(p.slider_min_mv >= 2450 && p.slider_min_mv <= p.slider_max_mv, "{}", p.model);
                assert!(p.default_target_mv >= p.slider_min_mv && p.default_target_mv <= p.slider_max_mv, "{}", p.model);
                assert!(p.fresh_vbat0_mv >= 2450 && p.fresh_vbat1_mv >= p.fresh_vbat0_mv, "{}", p.model);
            }
        }
        assert_eq!(mode_b_models, vec!["PJZ110", "CPH2653", "CPH2655", "RMX5010"]);
        let gt8p = lookup_profile("RMX5200").unwrap();
        assert_eq!(gt8p.lock_class, LockClass::ProgressiveDdrc);
        assert!(!gt8p.allow_mode_b);
        assert_eq!(gt8p.fresh_vbat0_mv, 2750);
        assert_eq!(gt8p.fresh_vbat1_mv, 2900);
    }
}
