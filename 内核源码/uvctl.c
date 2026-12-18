// SPDX-License-Identifier: GPL-2.0
/*
 * uvctl.c - 欧加系多机型关机电压与电量计终止电压控制内核辅助模块（Mode B 按需加载）
 *
 * 零硬编码指令扫描 + 统一虚拟电量计抽象层（跨 Linux 6.1/6.6/6.12/6.18、ColorOS 14–17、高通 & 天玑）：
 *   1. kp_get        : oplus_comm_update_vbat_uv_thr（动态扫描 ldr wRt,[xRn]; str wRt,[xRm]）
 *   2. kp_show       : vbat_uv_show（动态扫描函数边界内唯一 bl，覆写 w2）
 *   3. kp_term_get   : oplus_chg_vg_get_batt_deep_term_volt（动态扫描 mov xRd,x1 与唯一 blr 后 +4，写回 *xRd）
 *   4. kp_term_entry : oplus_chg_vg_get_batt_deep_term_volt+0x0（入口捕获虚拟电量计 ic_dev 指针）
 *   5. kp_term_set   : oplus_chg_vg_set_batt_deep_term_volt+0x0（动态判别 C14/15 int* vs C16/17 int ABI）
 *   6. kp_ddrc       : oplus_chg_vg_set_batt_deep_dischg_count+0x0（无充电事件时补捕获 ic_dev）
 *
 * 严格约束：
 *   - 仅依赖 <=9 个最小 GKI KMI 符号（当前仅 7 个），并发与清零使用内联原语，跨同代小版本免重编加载；
 *   - 所有内核函数指针调用均加 no_sanitize("kcfi") 兼容 CONFIG_CFI_CLANG / CONFIG_CFI；
 *   - 任意扫描或必需探针注册失败即严格 fail-closed 回滚已注册探针并返回错误码（由用户态优雅降级 Mode A）。
 */
#include <linux/module.h>
#include <linux/moduleparam.h>
#include <linux/kprobes.h>
#include <linux/types.h>
#include <linux/kernel.h>
#include <linux/sched.h>
#include <linux/processor.h>

#ifndef CONFIG_ARM64
#error "uvctl requires arm64"
#endif

#define UV_TARGET_MV_DEFAULT 2800
#define UV_BASE_MV_DEFAULT   3060

#define KADDR_MIN 0xffff000000000000UL
#define KADDR_MAX ((unsigned long)-4095UL)

/* 兼容 ARM64 MTE / CONFIG_KASAN_HW_TAGS（按 TTBR1 bit 55 符号扩展去顶字节 tag） */
static inline bool kaddr_valid(unsigned long p)
{
	unsigned long u = (unsigned long)((s64)(p << 8) >> 8);

	return u >= KADDR_MIN && u < KADDR_MAX;
}

static inline bool uv_is_func_prologue(u32 w)
{
	/* paciasp (0xD503233F), bti c (0xD503245F), bti jc (0xD50324DF) */
	return w == 0xD503233Fu || w == 0xD503245Fu || w == 0xD50324DFu;
}

static inline bool uv_is_ret_insn(u32 w)
{
	/* ret (0xD65F03C0), retaa (0xD65F0BFF), retab (0xD65F0FFF) */
	return w == 0xD65F03C0u || w == 0xD65F0BFFu || w == 0xD65F0FFFu;
}

static int uv_target_mv = UV_TARGET_MV_DEFAULT;
static int uv_base_mv   = UV_BASE_MV_DEFAULT;
static int uv_term_mv   = 2540;
static int uv_bypass;
static bool uv_initialized;

static int uv_override_busy;
static int uv_adsp_write_busy;
static int uv_adsp_read_busy;

static void uv_override_apply(void);
static void uv_override_clear(void);
static int uv_itoa(char *buf, int v);
static int uv_itoa_raw(char *buf, int v);

static inline bool uv_busy_trylock(int *flag)
{
	int expected = 0;

	return __atomic_compare_exchange_n(flag, &expected, 1, false,
					   __ATOMIC_ACQ_REL, __ATOMIC_RELAXED);
}

static inline void uv_busy_lock(int *flag)
{
	while (!uv_busy_trylock(flag))
		cpu_relax();
}

static inline void uv_busy_unlock(int *flag)
{
	__atomic_store_n(flag, 0, __ATOMIC_RELEASE);
}

static inline void uv_wait_idle(int *flag)
{
	unsigned int spins = 0;

	while (__atomic_load_n(flag, __ATOMIC_ACQUIRE) != 0 && spins++ < 1000000u)
		cpu_relax();
}

/*
 * 由关机电压 V_s 与机型基线 base_mv 派生电量计学习终止电压 T：
 *   base_mv > 0 且 V_s < base_mv 时 T = 2 * V_s - base_mv；
 *   否则 T = V_s（如 base_mv == 0 或恢复原厂态）。
 */
static int uv_derive_term(int vs, int base)
{
	int t = (base > 0 && vs < base) ? (2 * vs - base) : vs;

	if (t < 2000)
		t = 2000;
	if (t > 5000)
		t = 5000;
	return t;
}

/* 参数：uv_base_mv（机型学习基线，0 = 禁用放大派生，默认 3060） */
static int uv_base_mv_set(const char *val, const struct kernel_param *kp)
{
	int v, target, term;

	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	if (v != 0 && (v < 2400 || v > 4500))
		return -EINVAL;
	WRITE_ONCE(uv_base_mv, v);
	target = READ_ONCE(uv_target_mv);
	term = uv_derive_term(target, v);
	WRITE_ONCE(uv_term_mv, term);
	if (READ_ONCE(uv_initialized) && !READ_ONCE(uv_bypass))
		uv_override_apply();
	return 0;
}

static int uv_base_mv_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa(buf, READ_ONCE(uv_base_mv));
}

static const struct kernel_param_ops uv_base_mv_ops = {
	.set = uv_base_mv_set,
	.get = uv_base_mv_get,
};
module_param_cb(uv_base_mv, &uv_base_mv_ops, NULL, 0644);
MODULE_PARM_DESC(uv_base_mv, "base term voltage for T=2*V_s-base derivation (0=no offset, default 3060)");

/* 参数：uv_target_mv */
static int uv_target_mv_set(const char *val, const struct kernel_param *kp)
{
	int v, term;

	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	if (v < 2000 || v > 5000) {
		pr_warn("uvctl: uv_target_mv %d mV out of 2000~5000\n", v);
		return -EINVAL;
	}
	term = uv_derive_term(v, READ_ONCE(uv_base_mv));
	WRITE_ONCE(uv_target_mv, v);
	WRITE_ONCE(uv_term_mv, term);
	if (READ_ONCE(uv_initialized) && !READ_ONCE(uv_bypass))
		uv_override_apply();
	return 0;
}

static int uv_target_mv_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa(buf, READ_ONCE(uv_target_mv));
}

static const struct kernel_param_ops uv_target_mv_ops = {
	.set = uv_target_mv_set,
	.get = uv_target_mv_get,
};
module_param_cb(uv_target_mv, &uv_target_mv_ops, NULL, 0644);
MODULE_PARM_DESC(uv_target_mv, "forced shutdown voltage V_s in mV (2000~5000)");

/* 参数：uv_term_mv（只读派生口径，外部写入触发重新派生防错乱） */
static int uv_term_mv_set(const char *val, const struct kernel_param *kp)
{
	int v, target, term;

	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	target = READ_ONCE(uv_target_mv);
	term = uv_derive_term(target, READ_ONCE(uv_base_mv));
	WRITE_ONCE(uv_term_mv, term);
	if (READ_ONCE(uv_initialized) && !READ_ONCE(uv_bypass))
		uv_override_apply();
	return 0;
}

static int uv_term_mv_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa(buf, READ_ONCE(uv_term_mv));
}

static const struct kernel_param_ops uv_term_mv_ops = {
	.set = uv_term_mv_set,
	.get = uv_term_mv_get,
};
module_param_cb(uv_term_mv, &uv_term_mv_ops, NULL, 0644);
MODULE_PARM_DESC(uv_term_mv, "derived gauge learning term voltage T in mV");

/* 动态扫描解析出的运行期状态 */
static unsigned int cur_comm_get_off;
static int cur_comm_get_reg = 8;
static unsigned int cur_show_off;
static unsigned int cur_vg_get_off;
static int cur_vg_get_ptr_reg = 21;
static int cur_set_ptr; /* 0: (dev, int), 1: (dev, int*) */
static int uv_override_expected = 4;

/* 电量计直读与主动写盘状态（内建原子锁 + current 线程指针隔离） */
static void *uv_dev;
static void *uv_set_addr;
static void *uv_get_addr;
static int   uv_last_volt;
static int   uv_adsp_raw;
static struct task_struct *uv_self_write_task;
static struct task_struct *uv_self_read_task;

static noinline void *uv_kprobe_sym_raw(const char *sym)
{
	struct kprobe kp;
	volatile u8 *p = (volatile u8 *)&kp;
	size_t i;
	void *addr = NULL;

	/* 手动清零避免编译器生成对 memset 的外部符号依赖 */
	for (i = 0; i < sizeof(kp); i++)
		p[i] = 0;
	kp.symbol_name = sym;

	if (!register_kprobe(&kp)) {
		addr = kp.addr;
		unregister_kprobe(&kp);
	}
	return addr;
}

static void *uv_resolve_sym(const char *mod_sym, const char *plain_sym)
{
	void *addr = uv_kprobe_sym_raw(mod_sym);

	if (!addr)
		addr = uv_kprobe_sym_raw(plain_sym);
	return addr;
}

static inline u32 uv_rd_insn(void *base, unsigned int idx)
{
	return READ_ONCE(*((const u32 *)base + idx));
}

/*
 * 扫描 oplus_comm_update_vbat_uv_thr：
 * 匹配函数边界内连续的 `ldr wRt, [xRn]` (0xB9400000) + `str wRt, [xRm]` (0xB9000000, Rm in 19..28, Rt < 31)。
 */
static int uv_scan_comm_get(void *fn)
{
	unsigned int i;

	if (!kaddr_valid((unsigned long)fn))
		return -ENOENT;
	for (i = 0; i < 23; i++) {
		u32 w0 = uv_rd_insn(fn, i);
		u32 w1;

		if (i >= 2 && (uv_is_func_prologue(w0) || uv_is_ret_insn(w0)))
			break;
		w1 = uv_rd_insn(fn, i + 1);
		if (uv_is_func_prologue(w1))
			break;

		if ((w0 & 0xFFFFFC00u) == 0xB9400000u &&
		    (w1 & 0xFFFFFC00u) == 0xB9000000u) {
			int rt0 = (int)(w0 & 0x1Fu);
			int rt1 = (int)(w1 & 0x1Fu);
			int rm  = (int)((w1 >> 5) & 0x1Fu);

			if (rt0 == rt1 && rt0 < 31 && rm >= 19 && rm <= 28) {
				cur_comm_get_off = (i + 1) * 4;
				cur_comm_get_reg = rt0;
				return 0;
			}
		}
	}
	return -EINVAL;
}

/*
 * 扫描 vbat_uv_show：
 * 匹配函数边界内（最多 16 条指令，遇 ret/新序言即止）唯一的 `bl <target>` (0x94000000)，
 * 并拒绝向 x2 加载格式串指针（adrp x2）的 4 参 snprintf 变体。
 */
static int uv_scan_vbat_show(void *fn)
{
	unsigned int i;
	int found = -1;
	bool x2_is_ptr = false;

	if (!kaddr_valid((unsigned long)fn))
		return -ENOENT;
	for (i = 0; i < 16; i++) {
		u32 w = uv_rd_insn(fn, i);

		if (i >= 2 && (uv_is_func_prologue(w) || uv_is_ret_insn(w)))
			break;
		/* adrp x2, ... => 0x90000002 (mask 0x9F00001F == 0x90000002) */
		if (found < 0 && (w & 0x9F00001Fu) == 0x90000002u)
			x2_is_ptr = true;
		if ((w & 0xFC000000u) == 0x94000000u) {
			if (found >= 0)
				return -EINVAL;
			found = (int)i;
		}
	}
	if (found < 0 || x2_is_ptr)
		return -EINVAL;
	cur_show_off = (unsigned int)found * 4;
	return 0;
}

/*
 * 扫描 oplus_chg_vg_get_batt_deep_term_volt：
 * 1) 函数边界内前 24 条指令找到 `mov xRd, x1` (0xAA0103E0, Rd in 19..28) 定位 int* 输出指针寄存器；
 * 2) 函数边界内前 95 条指令找到唯一 `blr xRn` (0xD63F0000)，要求 ptr_idx < blr_idx 且下一条 (+4) 在边界内。
 */
static int uv_scan_vg_get(void *fn)
{
	unsigned int i;
	int ptr_reg = -1;
	int ptr_idx = -1;
	int blr_idx = -1;

	if (!kaddr_valid((unsigned long)fn))
		return -ENOENT;
	for (i = 0; i < 95; i++) {
		u32 w = uv_rd_insn(fn, i);

		if (i >= 2 && uv_is_func_prologue(w))
			break;
		if (i < 24 && ptr_reg < 0 && (w & 0xFFFFFFE0u) == 0xAA0103E0u) {
			int rd = (int)(w & 0x1Fu);

			if (rd >= 19 && rd <= 28) {
				ptr_reg = rd;
				ptr_idx = (int)i;
			}
		}
		if ((w & 0xFFFFFC1Fu) == 0xD63F0000u) {
			if (blr_idx >= 0)
				return -EINVAL;
			blr_idx = (int)i;
		}
	}
	if (ptr_reg < 0 || blr_idx < 0 || ptr_idx >= blr_idx || blr_idx >= 94)
		return -EINVAL;
	if (uv_is_func_prologue(uv_rd_insn(fn, (unsigned int)(blr_idx + 1))))
		return -EINVAL;
	cur_vg_get_ptr_reg = ptr_reg;
	cur_vg_get_off = (unsigned int)(blr_idx + 1) * 4;
	return 0;
}

/*
 * 扫描 oplus_chg_vg_set_batt_deep_term_volt（函数边界内最多 32 条指令）判别 ABI：
 *   mov wRd, w1 (0x2A0103E0, Rd in 19..28) => set_ptr = 0 (C16/17: (dev, int))
 *   mov xRd, x1 (0xAA0103E0, Rd in 19..28) => set_ptr = 1 (C14/15: (dev, int*))
 */
static int uv_scan_vg_set(void *fn)
{
	unsigned int i;

	if (!kaddr_valid((unsigned long)fn))
		return -ENOENT;
	for (i = 0; i < 32; i++) {
		u32 w = uv_rd_insn(fn, i);

		if (i >= 2 && (uv_is_func_prologue(w) || uv_is_ret_insn(w)))
			break;
		if ((w & 0xFFFFFFE0u) == 0x2A0103E0u) {
			int rd = (int)(w & 0x1Fu);

			if (rd >= 19 && rd <= 28) {
				cur_set_ptr = 0;
				return 0;
			}
		}
		if ((w & 0xFFFFFFE0u) == 0xAA0103E0u) {
			int rd = (int)(w & 0x1Fu);

			if (rd >= 19 && rd <= 28) {
				cur_set_ptr = 1;
				return 0;
			}
		}
	}
	return -EINVAL;
}

/* votable 覆写 */
static void *uv_find_votable_fn;
static void *uv_vote_override_fn;
static int uv_override_ok;
static int uv_override_last_mv;
static int uv_override_last_term;

static const char * const uv_override_names[] = {
	"TARGET_TERM_VOLTAGE",
	"GAUGE_TERM_VOLTAGE",
	"GAUGE_SHUTDOWN_VOLTAGE",
	"TARGET_SHUTDOWN_VOLTAGE",
};

static noinline __attribute__((no_sanitize("kcfi")))
void *uv_call_find_votable(const char *name, void *fn)
{
	void *(*f)(const char *) = fn;

	return f(name);
}

static noinline __attribute__((no_sanitize("kcfi")))
int uv_call_vote_override(void *v, const char *client, bool active, int mv,
			  bool force, void *fn)
{
	int (*f)(void *, const char *, bool, int, bool) = fn;

	return f(v, client, active, mv, force);
}

static void uv_override_apply(void)
{
	int i, found = 0, ok;
	int target, term, expected;
	void *find_fn, *ov_fn;
	bool has_target_term = false;

	uv_busy_lock(&uv_override_busy);
	if (!READ_ONCE(uv_initialized) || READ_ONCE(uv_bypass)) {
		uv_busy_unlock(&uv_override_busy);
		return;
	}

	target = READ_ONCE(uv_target_mv);
	term = READ_ONCE(uv_term_mv);
	find_fn = READ_ONCE(uv_find_votable_fn);
	ov_fn = READ_ONCE(uv_vote_override_fn);

	if (!find_fn || !ov_fn) {
		find_fn = uv_resolve_sym("oplus_chg_v2:find_votable", "find_votable");
		ov_fn = uv_resolve_sym("oplus_chg_v2:vote_override", "vote_override");
		WRITE_ONCE(uv_find_votable_fn, find_fn);
		WRITE_ONCE(uv_vote_override_fn, ov_fn);
	}
	if (!kaddr_valid((unsigned long)find_fn) || !kaddr_valid((unsigned long)ov_fn)) {
		WRITE_ONCE(uv_override_ok, 0);
		pr_warn_once("uvctl: find_votable/vote_override unavailable\n");
		uv_busy_unlock(&uv_override_busy);
		return;
	}

	for (i = 0; i < ARRAY_SIZE(uv_override_names); i++) {
		void *v = uv_call_find_votable(uv_override_names[i], find_fn);
		int mv = (i == 0) ? term : target;
		int rc;

		if (!kaddr_valid((unsigned long)v))
			continue;
		if (i == 0)
			has_target_term = true;
		rc = uv_call_vote_override(v, "UVCTL", true, mv, false, ov_fn);
		if (rc) {
			pr_warn("uvctl: vote_override %s=%d failed rc=%d\n",
				uv_override_names[i], mv, rc);
			continue;
		}
		found++;
	}

	expected = has_target_term ? 4 : 2;
	WRITE_ONCE(uv_override_expected, expected);
	ok = (found >= expected);
	WRITE_ONCE(uv_override_ok, ok);
	if (found && (uv_override_last_mv != target ||
		      uv_override_last_term != term || !ok)) {
		pr_info("uvctl: votable override %d/%d (expected %d) target_term=%d vs=%d mV\n",
			found, (int)ARRAY_SIZE(uv_override_names),
			expected, term, target);
		uv_override_last_mv = target;
		uv_override_last_term = term;
	}
	uv_busy_unlock(&uv_override_busy);
}

static int uv_apply_set(const char *val, const struct kernel_param *kp)
{
	if (!READ_ONCE(uv_initialized))
		return -EAGAIN;
	if (!READ_ONCE(uv_bypass))
		uv_override_apply();
	return 0;
}

static int uv_apply_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa(buf, READ_ONCE(uv_override_ok) ? 1 : 0);
}

static const struct kernel_param_ops uv_apply_ops = {
	.set = uv_apply_set,
	.get = uv_apply_get,
};
module_param_cb(uv_apply, &uv_apply_ops, NULL, 0644);
MODULE_PARM_DESC(uv_apply, "write to re-apply votable overrides; read 1 when ready");

static void uv_override_clear(void)
{
	int i;
	void *find_fn, *ov_fn;

	uv_busy_lock(&uv_override_busy);
	find_fn = READ_ONCE(uv_find_votable_fn);
	ov_fn = READ_ONCE(uv_vote_override_fn);
	WRITE_ONCE(uv_override_ok, 0);
	if (kaddr_valid((unsigned long)find_fn) && kaddr_valid((unsigned long)ov_fn)) {
		for (i = 0; i < ARRAY_SIZE(uv_override_names); i++) {
			void *v = uv_call_find_votable(uv_override_names[i], find_fn);

			if (kaddr_valid((unsigned long)v))
				uv_call_vote_override(v, "UVCTL", false, 0, false, ov_fn);
		}
	}
	uv_override_last_mv = 0;
	uv_override_last_term = 0;
	uv_busy_unlock(&uv_override_busy);
}

/* 虚拟电量计终止电压直读/直写跳板（绕过 kCFI 严格签名校验） */
static noinline __attribute__((no_sanitize("kcfi")))
int uv_call_setter_val(void *dev, int volt, void *fn)
{
	int (*f)(void *, int) = fn;

	return f(dev, volt);
}

static noinline __attribute__((no_sanitize("kcfi")))
int uv_call_setter_ptr(void *dev, int *volt, void *fn)
{
	int (*f)(void *, int *) = fn;

	return f(dev, volt);
}

static noinline __attribute__((no_sanitize("kcfi")))
int uv_call_getter(void *dev, int *out, void *fn)
{
	int (*f)(void *, int *) = fn;

	return f(dev, out);
}

static int uv_itoa_raw(char *buf, int v)
{
	int n = 0, i;
	unsigned int u;

	if (v < 0) {
		buf[n++] = '-';
		u = 0u - (unsigned int)v;
	} else {
		u = (unsigned int)v;
	}
	if (u == 0) {
		buf[n++] = '0';
	} else {
		char rev[12];
		int r = 0;

		while (u > 0) {
			rev[r++] = '0' + (u % 10u);
			u /= 10u;
		}
		for (i = r - 1; i >= 0; i--)
			buf[n++] = rev[i];
	}
	buf[n] = '\0';
	return n;
}

static int uv_itoa(char *buf, int v)
{
	int n = uv_itoa_raw(buf, v);

	buf[n++] = '\n';
	buf[n] = '\0';
	return n;
}

/* 参数：resume（写 1 启用 hook + override；写 0 旁路并清 override；读回 1=启用 0=旁路） */
static int uv_resume_set(const char *val, const struct kernel_param *kp)
{
	int v;

	if (kstrtoint(val, 10, &v) || (v != 0 && v != 1))
		return -EINVAL;
	WRITE_ONCE(uv_bypass, v ? 0 : 1);
	if (v) {
		if (READ_ONCE(uv_initialized))
			uv_override_apply();
		pr_info("uvctl: resume=1 (hooks active)\n");
	} else {
		if (READ_ONCE(uv_initialized))
			uv_override_clear();
		pr_info("uvctl: resume=0 (hooks bypassed)\n");
	}
	return 0;
}

static int uv_resume_get(char *buf, const struct kernel_param *kp)
{
	buf[0] = READ_ONCE(uv_bypass) ? '0' : '1';
	buf[1] = '\n';
	buf[2] = '\0';
	return 2;
}

static const struct kernel_param_ops uv_resume_ops = {
	.set = uv_resume_set,
	.get = uv_resume_get,
};
module_param_cb(resume, &uv_resume_ops, NULL, 0644);
MODULE_PARM_DESC(resume, "1=enable hooks & override, 0=bypass & clear");

/* 参数：adsp_write（经虚拟电量计主动写入终止电压） */
static int uv_adsp_write_set(const char *val, const struct kernel_param *kp)
{
	int v, rc;
	void *dev, *set_addr;

	if (!READ_ONCE(uv_initialized))
		return -EAGAIN;
	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	if (v == 0)
		return 0;
	if (v < 2000 || v > 5000)
		return -EINVAL;

	dev = READ_ONCE(uv_dev);
	set_addr = READ_ONCE(uv_set_addr);
	if (!kaddr_valid((unsigned long)dev) || !kaddr_valid((unsigned long)set_addr))
		return -EAGAIN;
	if (!uv_busy_trylock(&uv_adsp_write_busy))
		return -EBUSY;
	if (!READ_ONCE(uv_initialized)) {
		uv_busy_unlock(&uv_adsp_write_busy);
		return -ENODEV;
	}

	WRITE_ONCE(uv_self_write_task, current);
	if (cur_set_ptr)
		rc = uv_call_setter_ptr(dev, &v, set_addr);
	else
		rc = uv_call_setter_val(dev, v, set_addr);
	WRITE_ONCE(uv_self_write_task, NULL);
	uv_busy_unlock(&uv_adsp_write_busy);

	if (rc < 0) {
		pr_warn("uvctl: [adsp_write] %d mV failed rc=%d\n", v, rc);
		return rc;
	}
	WRITE_ONCE(uv_last_volt, v);
	pr_info("uvctl: [adsp_write] wrote %d mV rc=%d\n", v, rc);
	return 0;
}

static int uv_lastvolt_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa_raw(buf, READ_ONCE(uv_last_volt));
}

static const struct kernel_param_ops uv_adsp_write_ops = {
	.set = uv_adsp_write_set,
	.get = uv_lastvolt_get,
};
module_param_cb(adsp_write, &uv_adsp_write_ops, NULL, 0644);
MODULE_PARM_DESC(adsp_write, "write deep_term_volt via virtual gauge");

static bool uv_adsp_debug;
module_param_named(adsp_debug, uv_adsp_debug, bool, 0644);
MODULE_PARM_DESC(adsp_debug, "1 = print adsp_read diagnostics");

/* 参数：adsp_read（经虚拟电量计直读硬件当前终止电压） */
static int uv_adsp_read_set(const char *val, const struct kernel_param *kp)
{
	int out = 0, rc;
	void *dev, *get_addr;

	if (!READ_ONCE(uv_initialized)) {
		WRITE_ONCE(uv_adsp_raw, 0);
		return -EAGAIN;
	}
	dev = READ_ONCE(uv_dev);
	get_addr = READ_ONCE(uv_get_addr);

	if (!kaddr_valid((unsigned long)dev) || !kaddr_valid((unsigned long)get_addr)) {
		WRITE_ONCE(uv_adsp_raw, 0);
		return -EAGAIN;
	}
	if (!uv_busy_trylock(&uv_adsp_read_busy))
		return -EBUSY;
	if (!READ_ONCE(uv_initialized)) {
		uv_busy_unlock(&uv_adsp_read_busy);
		return -ENODEV;
	}

	WRITE_ONCE(uv_self_read_task, current);
	rc = uv_call_getter(dev, &out, get_addr);
	WRITE_ONCE(uv_self_read_task, NULL);
	uv_busy_unlock(&uv_adsp_read_busy);

	if (rc < 0) {
		WRITE_ONCE(uv_adsp_raw, 0);
		if (uv_adsp_debug)
			pr_warn("uvctl: adsp_read failed rc=%d\n", rc);
		return rc;
	}
	WRITE_ONCE(uv_adsp_raw, out);
	if (uv_adsp_debug)
		pr_info("uvctl: adsp_read = %d mV (rc=%d)\n", out, rc);
	return 0;
}

static int uv_adsp_read_get(char *buf, const struct kernel_param *kp)
{
	return uv_itoa(buf, READ_ONCE(uv_adsp_raw));
}

static const struct kernel_param_ops uv_adsp_read_ops = {
	.set = uv_adsp_read_set,
	.get = uv_adsp_read_get,
};
module_param_cb(adsp_read, &uv_adsp_read_ops, NULL, 0644);
MODULE_PARM_DESC(adsp_read, "write anything to read hardware deep_term_volt");

/* ============================================================================
 * 6 个 kprobe 挂钩点（零硬编码偏移）
 * ========================================================================== */

static int uv_comm_get_pre(struct kprobe *p, struct pt_regs *regs)
{
	if (!READ_ONCE(uv_bypass))
		regs->regs[cur_comm_get_reg] = READ_ONCE(uv_target_mv);
	return 0;
}

static int uv_show_pre(struct kprobe *p, struct pt_regs *regs)
{
	if (!READ_ONCE(uv_bypass))
		regs->regs[2] = READ_ONCE(uv_target_mv);
	return 0;
}

static int uv_term_entry_pre(struct kprobe *p, struct pt_regs *regs)
{
	unsigned long dev = (unsigned long)regs->regs[0];

	if (kaddr_valid(dev))
		WRITE_ONCE(uv_dev, (void *)dev);
	return 0;
}

static int uv_term_get_pre(struct kprobe *p, struct pt_regs *regs)
{
	if (!READ_ONCE(uv_bypass) && READ_ONCE(uv_self_read_task) != current) {
		if ((int)regs->regs[0] >= 0) {
			unsigned long ptr = (unsigned long)regs->regs[cur_vg_get_ptr_reg];

			if (kaddr_valid(ptr) && !(ptr & 3))
				WRITE_ONCE(*(int *)ptr, READ_ONCE(uv_term_mv));
		}
	}
	return 0;
}

static int uv_term_set_pre(struct kprobe *p, struct pt_regs *regs)
{
	unsigned long dev = (unsigned long)regs->regs[0];

	if (kaddr_valid(dev) && !READ_ONCE(uv_dev))
		WRITE_ONCE(uv_dev, (void *)dev);

	if (!READ_ONCE(uv_bypass) && READ_ONCE(uv_self_write_task) != current) {
		int term = READ_ONCE(uv_term_mv);

		if (cur_set_ptr) {
			unsigned long ptr = (unsigned long)regs->regs[1];

			if (kaddr_valid(ptr) && !(ptr & 3))
				WRITE_ONCE(*(int *)ptr, term);
		} else {
			regs->regs[1] = (unsigned long)(unsigned int)term;
		}
	}
	return 0;
}

static int uv_ddrc_entry_pre(struct kprobe *p, struct pt_regs *regs)
{
	if (!READ_ONCE(uv_dev)) {
		unsigned long dev = (unsigned long)regs->regs[0];

		if (kaddr_valid(dev))
			WRITE_ONCE(uv_dev, (void *)dev);
	}
	return 0;
}

static struct kprobe kp_get = { .pre_handler = uv_comm_get_pre };
static struct kprobe kp_show = { .pre_handler = uv_show_pre };
static struct kprobe kp_term_entry = { .pre_handler = uv_term_entry_pre };
static struct kprobe kp_term_get = { .pre_handler = uv_term_get_pre };
static struct kprobe kp_term_set = { .pre_handler = uv_term_set_pre };
static struct kprobe kp_ddrc = { .pre_handler = uv_ddrc_entry_pre };

static void uv_unregister_all(void)
{
	if (kp_ddrc.addr) {
		unregister_kprobe(&kp_ddrc);
		kp_ddrc.addr = NULL;
	}
	if (kp_term_set.addr) {
		unregister_kprobe(&kp_term_set);
		kp_term_set.addr = NULL;
	}
	if (kp_term_get.addr) {
		unregister_kprobe(&kp_term_get);
		kp_term_get.addr = NULL;
	}
	if (kp_term_entry.addr) {
		unregister_kprobe(&kp_term_entry);
		kp_term_entry.addr = NULL;
	}
	if (kp_show.addr) {
		unregister_kprobe(&kp_show);
		kp_show.addr = NULL;
	}
	if (kp_get.addr) {
		unregister_kprobe(&kp_get);
		kp_get.addr = NULL;
	}
}

static int __init uvctl_init(void)
{
	void *comm_get_fn, *show_fn, *vg_get_fn, *vg_set_fn, *vg_ddrc_fn;
	void *find_fn, *ov_fn;
	int ret;

	WRITE_ONCE(uv_term_mv, uv_derive_term(READ_ONCE(uv_target_mv), READ_ONCE(uv_base_mv)));

	comm_get_fn = uv_resolve_sym("oplus_chg_v2:oplus_comm_update_vbat_uv_thr",
				     "oplus_comm_update_vbat_uv_thr");
	show_fn     = uv_resolve_sym("oplus_chg_v2:vbat_uv_show", "vbat_uv_show");
	vg_get_fn   = uv_resolve_sym("oplus_chg_v2:oplus_chg_vg_get_batt_deep_term_volt",
				     "oplus_chg_vg_get_batt_deep_term_volt");
	vg_set_fn   = uv_resolve_sym("oplus_chg_v2:oplus_chg_vg_set_batt_deep_term_volt",
				     "oplus_chg_vg_set_batt_deep_term_volt");
	vg_ddrc_fn  = uv_resolve_sym("oplus_chg_v2:oplus_chg_vg_set_batt_deep_dischg_count",
				     "oplus_chg_vg_set_batt_deep_dischg_count");

	if (!comm_get_fn || !show_fn || !vg_get_fn || !vg_set_fn) {
		pr_err("uvctl: missing required oplus_chg_v2 symbols -- fail-closed\n");
		return -ENOENT;
	}

	if (uv_scan_comm_get(comm_get_fn)) {
		pr_err("uvctl: oplus_comm_update_vbat_uv_thr scan failed -- fail-closed\n");
		return -EINVAL;
	}
	if (uv_scan_vbat_show(show_fn)) {
		pr_err("uvctl: vbat_uv_show scan failed -- fail-closed\n");
		return -EINVAL;
	}
	if (uv_scan_vg_get(vg_get_fn)) {
		pr_err("uvctl: oplus_chg_vg_get_batt_deep_term_volt scan failed -- fail-closed\n");
		return -EINVAL;
	}
	if (uv_scan_vg_set(vg_set_fn)) {
		pr_err("uvctl: oplus_chg_vg_set_batt_deep_term_volt scan failed -- fail-closed\n");
		return -EINVAL;
	}

	WRITE_ONCE(uv_get_addr, vg_get_fn);
	WRITE_ONCE(uv_set_addr, vg_set_fn);

	/* 预先解析 votable 符号，避免后续热路径二次探针解析 */
	find_fn = uv_resolve_sym("oplus_chg_v2:find_votable", "find_votable");
	ov_fn   = uv_resolve_sym("oplus_chg_v2:vote_override", "vote_override");
	if (kaddr_valid((unsigned long)find_fn))
		WRITE_ONCE(uv_find_votable_fn, find_fn);
	if (kaddr_valid((unsigned long)ov_fn))
		WRITE_ONCE(uv_vote_override_fn, ov_fn);

	/* 仅在注册正上方赋值 .addr，确保失败回滚绝不对未注册 kprobe 调 unregister_kprobe */
	kp_get.addr = (kprobe_opcode_t *)((u8 *)comm_get_fn + cur_comm_get_off);
	ret = register_kprobe(&kp_get);
	if (ret) {
		kp_get.addr = NULL;
		goto err_fail;
	}

	kp_show.addr = (kprobe_opcode_t *)((u8 *)show_fn + cur_show_off);
	ret = register_kprobe(&kp_show);
	if (ret) {
		kp_show.addr = NULL;
		goto err_fail;
	}

	kp_term_entry.addr = (kprobe_opcode_t *)vg_get_fn;
	ret = register_kprobe(&kp_term_entry);
	if (ret) {
		kp_term_entry.addr = NULL;
		goto err_fail;
	}

	kp_term_get.addr = (kprobe_opcode_t *)((u8 *)vg_get_fn + cur_vg_get_off);
	ret = register_kprobe(&kp_term_get);
	if (ret) {
		kp_term_get.addr = NULL;
		goto err_fail;
	}

	kp_term_set.addr = (kprobe_opcode_t *)vg_set_fn;
	ret = register_kprobe(&kp_term_set);
	if (ret) {
		kp_term_set.addr = NULL;
		goto err_fail;
	}

	if (vg_ddrc_fn) {
		kp_ddrc.addr = (kprobe_opcode_t *)vg_ddrc_fn;
		if (register_kprobe(&kp_ddrc)) {
			kp_ddrc.addr = NULL;
			pr_warn("uvctl: optional kp_ddrc register failed\n");
		}
	}

	WRITE_ONCE(uv_initialized, true);
	if (!READ_ONCE(uv_bypass))
		uv_override_apply();

	pr_info("uvctl: v13 ready (comm+%#x w%d, show+%#x, vg_get+%#x x%d, ABI=%s, expected_vot=%d)\n",
		cur_comm_get_off, cur_comm_get_reg, cur_show_off,
		cur_vg_get_off, cur_vg_get_ptr_reg,
		cur_set_ptr ? "(dev,int*)" : "(dev,int)",
		READ_ONCE(uv_override_expected));
	return 0;

err_fail:
	pr_err("uvctl: kprobe registration failed rc=%d -- rolling back registered probes\n", ret);
	uv_unregister_all();
	return ret;
}

static void __exit uvctl_exit(void)
{
	/* 1. 立即关闭新入口与全部探针覆写逻辑 */
	WRITE_ONCE(uv_initialized, false);
	WRITE_ONCE(uv_bypass, 1);

	/* 2. 等待在途 sysfs 参数并发操作彻底退出，防释放 .rodata 后残留覆写/UAF */
	uv_wait_idle(&uv_override_busy);
	uv_wait_idle(&uv_adsp_write_busy);
	uv_wait_idle(&uv_adsp_read_busy);

	/* 3. 先注销全部 kprobe（含 RCU 同步），再清 votable 覆写，确保原厂回调不被拦截 */
	uv_unregister_all();
	uv_override_clear();
	pr_info("uvctl: unloaded\n");
}

module_init(uvctl_init);
module_exit(uvctl_exit);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("aapplle");
MODULE_DESCRIPTION("OPlus multi-device shutdown & virtual gauge deep_term_volt control module");
MODULE_VERSION("13.0");
