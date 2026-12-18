#!/system/bin/sh
SKIPUNZIP=0

_arch="${ARCH:-}"
_uname_m="$(uname -m 2>/dev/null | tr -d '\r')"
if [ "$_arch" != "arm64" ] && [ "$_uname_m" != "aarch64" ]; then
    abort "! 本模块仅支持 arm64 (aarch64) 设备（当前: ${_arch:-unknown}/${_uname_m:-unknown}）"
fi

_ver=$(awk -F= '$1=="version"{print $2; exit}' "$MODPATH/module.prop" 2>/dev/null | tr -d '\r ')
_model=$(getprop ro.product.model 2>/dev/null | tr -d '\r')
_krel=$(cat /proc/sys/kernel/osrelease 2>/dev/null | tr -d '\r')
ui_print "- 欧加电池解容 uvctl ${_ver:-v13}（多机型 Rust + COUI 通用版）"
[ -n "$_model" ] && ui_print "- 当前设备: ${_model} | 内核: ${_krel:-unknown}"

if [ -d /data/adb/modules/uv2800 ]; then
    ui_print "⚠️ 检测到旧版模块 uv2800 仍存在，请尽快卸载旧模块并重启避免冲突"
fi

_kept_conf=0
_modpath_norm=${MODPATH%/}
if [ -n "$_modpath_norm" ] && [ "$_modpath_norm" != "/data/adb/modules/uvctl" ]; then
    if [ -f /data/adb/modules/uvctl/uvctl.conf ]; then
        if cp -af /data/adb/modules/uvctl/uvctl.conf "$MODPATH/uvctl.conf" 2>/dev/null; then
            ui_print "- 保留已有配置: uvctl.conf"
            _kept_conf=1
        fi
    fi
    if [ -f /data/adb/modules/uvctl/state.conf ]; then
        cp -af /data/adb/modules/uvctl/state.conf "$MODPATH/state.conf" 2>/dev/null || true
    fi
    if [ -f /data/adb/modules/uvctl/devicepolicy.orig.xml ]; then
        cp -af /data/adb/modules/uvctl/devicepolicy.orig.xml "$MODPATH/devicepolicy.orig.xml" 2>/dev/null || true
    fi
    if [ -d /data/adb/modules/uvctl/logs ]; then
        mkdir -p "$MODPATH/logs"
        cp -af /data/adb/modules/uvctl/logs/. "$MODPATH/logs/" 2>/dev/null || true
    fi
elif [ -f "$MODPATH/uvctl.conf" ]; then
    ui_print "- 保留现有配置: uvctl.conf"
    _kept_conf=1
fi
rm -f "$MODPATH/logs/.ko_insmod_pending" "$MODPATH/logs"/.*.tmp.* 2>/dev/null || true

set_perm_recursive "$MODPATH/bin" 0 0 0755 0755
if [ -d "$MODPATH/bin/ko" ]; then
    set_perm_recursive "$MODPATH/bin/ko" 0 0 0755 0644
fi

_init_msg=""
if [ "$_kept_conf" = "0" ] && [ ! -f "$MODPATH/uvctl.conf" ] && [ "${BOOTMODE:-true}" = "true" ] && [ -x "$MODPATH/bin/uvctl" ]; then
    _init_msg=$(MODDIR="$MODPATH" "$MODPATH/bin/uvctl" init-conf 2>/dev/null || true)
    [ -n "$_init_msg" ] && ui_print "- 已按机型自动标定: ${_init_msg}"
elif [ "${BOOTMODE:-true}" != "true" ] && [ ! -f "$MODPATH/uvctl.conf" ]; then
    ui_print "- Recovery 模式刷入：首次开机启动服务时将自动按本机 DTBO 标定"
fi

[ -d "$MODPATH/webroot" ] && set_perm_recursive "$MODPATH/webroot" 0 0 0755 0644
for _sf in post-fs-data.sh late-load.sh service.sh uninstall.sh; do
    [ -f "$MODPATH/$_sf" ] && set_perm "$MODPATH/$_sf" 0 0 0755
done
[ -f "$MODPATH/uvctl.conf" ] && set_perm "$MODPATH/uvctl.conf" 0 0 0644
[ -f "$MODPATH/state.conf" ] && set_perm "$MODPATH/state.conf" 0 0 0644
[ -f "$MODPATH/devicepolicy.orig.xml" ] && set_perm "$MODPATH/devicepolicy.orig.xml" 0 0 0600

if [ "$_kept_conf" = "1" ]; then
    ui_print "- 覆盖升级完成，已保留原有模式与电压设置"
elif echo "$_init_msg" | grep -q "supported=false"; then
    ui_print "⚠️ 当前机型无硅碳 ddrc_strategy 表，模块将保持安全只读诊断态"
else
    ui_print "- 默认启用 Mode A1（纯用户态改关机电压，免 .ko / 零写芯片 / 卸载无残留）"
fi
