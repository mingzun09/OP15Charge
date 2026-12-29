// SPDX-License-Identifier: GPL-2.0
/*
 * uvctl.c - 一加 15（PLK110 / SM8850 / ColorOS 17 / GKI 6.12）独立电池解容内核模块（Mode B 按需加载）
 *
 * 移植自 aapplle/op13-battery-unlock (uvctl v13.0) 并针对一加 15 安全强化：
 *   1. 默认旁路安全加载（uv_bypass=1）：insmod 瞬间绝不擅自覆写投票器或写入电量计，
 *      仅在用户态完成安全门禁、写入本机 uv_base_mv / uv_target_mv 并显式置 resume=1 后生效；
 *   2. 一加 15 专属默认基线（UV_TARGET_MV_DEFAULT=2750, UV_BASE_MV_DEFAULT=2900, 派生下限 2400mV）；
 *   3. 零硬编码指令扫描（已在实机 ColorOS 17 oplus_chg_v2.ko 反汇编验证 4/4 命中）：
 *        - kp_get        : oplus_comm_update_vbat_uv_thr (+0x30 w8)
 *        - kp_show       : vbat_uv_show (+0x24 w2)
 *        - kp_term_entry : oplus_chg_vg_get_batt_deep_term_volt+0x0 (捕获 ic_dev)
 *        - kp_term_get   : oplus_chg_vg_get_batt_deep_term_volt (+0xf0 x21)
 *        - kp_term_set   : oplus_chg_vg_set_batt_deep_term_volt+0x0 (ABI=(dev,int))
 *        - kp_ddrc       : oplus_chg_vg_set_batt_deep_dischg_count+0x0 (补捕获 ic_dev)
 *   4. 最小 7 个 GKI 6.12 符号，全部间接函数指针调用标注 no_sanitize("kcfi")；
 *      与 cvchg.ko 零符号冲突、零 kprobe 地址冲突、零投票器冲突；
 *   5. 任意扫描或探针注册失败即严格 fail-closed 回滚，卸载期原子等待在途操作清零后再注销。
 */
#include <linux/module.h>
#include <linux/moduleparam.h>
#include <linux/kprobes.h>
#include <linux/mutex.h>
#include <linux/types.h>
#include <linux/kernel.h>
#include <linux/sched.h>
#include <linux/atomic.h>
#include <linux/uaccess.h>

#ifndef CONFIG_ARM64
#error "uvctl requires arm64"
#endif

/* 一加 15（PLK110）DTBO 实测安全基线：uv_thr=2750mV, fresh_vbat1=2900mV */
#define UV_TARGET_MV_DEFAULT 2750
#define UV_BASE_MV_DEFAULT   2900
#define UV_TERM_MV_FLOOR     2400

#define KADDR_MIN 0xffff000000000000UL
#define KADDR_MAX ((unsigned long)-4095UL)

/* 兼容 ARM64 MTE / CONFIG_KASAN_HW_TAGS（按 TTBR1 bit 55 符号扩展去顶字节 tag） */
static inline bool kaddr_range_ok(unsigned long p, size_t n)
{
	unsigned long u = (unsigned long)((s64)(p << 8) >> 8);

	if (!n || u < KADDR_MIN || u >= KADDR_MAX)
		return false;
	if (u + n < u || u + n > KADDR_MAX)
		return false;
	return true;
}

static inline bool kaddr_valid(unsigned long p)
{
	return kaddr_range_ok(p, 1);
}

static inline bool uv_rd_safe(void *dst, const void *src, size_t n)
{
	if (!kaddr_range_ok((unsigned long)src, n))
		return false;
	return copy_from_kernel_nofault(dst, src, n) == 0;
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
static int uv_term_mv   = 2600;
/* 默认旁路=1：安全加载不立刻改写投票器，由守护进程完成参数校验后再写 resume=1 激活 */
static int uv_bypass    = 1;
static bool uv_initialized;

static atomic_t uv_exiting = ATOMIC_INIT(0);
static atomic_t uv_adsp_write_busy = ATOMIC_INIT(0);
static atomic_t uv_adsp_read_busy = ATOMIC_INIT(0);
static DEFINE_MUTEX(uv_override_mutex);
static DEFINE_MUTEX(uv_adsp_write_mutex);
static DEFINE_MUTEX(uv_adsp_read_mutex);

static void uv_override_apply(void);
static void uv_override_clear(void);
static int uv_itoa(char *buf, int v);
static int uv_itoa_raw(char *buf, int v);

static inline bool uv_busy_trylock(atomic_t *flag)
{
	return atomic_cmpxchg(flag, 0, 1) == 0;
}

static inline void uv_busy_unlock(atomic_t *flag)
{
	atomic_set_release(flag, 0);
}

/*
 * 由关机电压 V_s 与一加 15 基线 base_mv (2900) 派生高通 ADSP QBG 学习终止电压 T：
 *   base_mv > 0 且 V_s < base_mv 时 T = 2 * V_s - base_mv（硬下限 2400mV）；
 *   否则 T = V_s（如 base_mv == 0 或恢复原厂态）。
 */
static int uv_derive_term(int vs, int base)
{
	int t = (base > 0 && vs < base) ? (2 * vs - base) : vs;

	if (t < UV_TERM_MV_FLOOR)
		t = UV_TERM_MV_FLOOR;
	if (t > 4500)
		t = 4500;
	return t;
}

/* 参数：uv_base_mv（机型学习基线，0 = 禁用放大派生，一加 15 默认 2900） */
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
MODULE_PARM_DESC(uv_base_mv, "base term voltage for T=2*V_s-base derivation (OP15 default 2900)");

/* 参数：uv_target_mv */
static int uv_target_mv_set(const char *val, const struct kernel_param *kp)
{
	int v, term;

	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	if (v < 2400 || v > 4500) {
		pr_warn("uvctl: uv_target_mv %d mV out of 2400~4500\n", v);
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
MODULE_PARM_DESC(uv_target_mv, "forced shutdown voltage V_s in mV (2400~4500)");

/* 参数：uv_term_mv（派生口径，外部写入触发重新派生防错乱） */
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

static inline bool uv_rd_insn_safe(void *base, unsigned int idx, u32 *out)
{
	unsigned long addr = (unsigned long)base + (unsigned long)idx * 4UL;

	if (addr & 3UL)
		return false;
	return uv_rd_safe(out, (const void *)addr, sizeof(*out));
}

/*
 * 扫描 oplus_comm_update_vbat_uv_thr：
 * 匹配函数边界内连续的 `ldr wRt, [xRn]` (0xB9400000) + `str wRt, [xRm]` (0xB9000000, Rm in 19..28, Rt < 31)。
 */
static int uv_scan_comm_get(void *fn)
{
	unsigned int i;

	if (!kaddr_range_ok((unsigned long)fn, 4))
		return -ENOENT;
	for (i = 0; i < 23; i++) {
		u32 w0 = 0, w1 = 0;

		if (!uv_rd_insn_safe(fn, i, &w0))
			return -EFAULT;
		if (i >= 2 && (uv_is_func_prologue(w0) || uv_is_ret_insn(w0)))
			break;
		if (!uv_rd_insn_safe(fn, i + 1, &w1))
			return -EFAULT;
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

	if (!kaddr_range_ok((unsigned long)fn, 4))
		return -ENOENT;
	for (i = 0; i < 16; i++) {
		u32 w = 0;

		if (!uv_rd_insn_safe(fn, i, &w))
			return -EFAULT;
		if (i >= 2 && (uv_is_func_prologue(w) || uv_is_ret_insn(w)))
			break;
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
	u32 next_w = 0;

	if (!kaddr_range_ok((unsigned long)fn, 4))
		return -ENOENT;
	for (i = 0; i < 95; i++) {
		u32 w = 0;

		if (!uv_rd_insn_safe(fn, i, &w))
			return -EFAULT;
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
	if (!uv_rd_insn_safe(fn, (unsigned int)(blr_idx + 1), &next_w) ||
	    uv_is_func_prologue(next_w))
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

	if (!kaddr_range_ok((unsigned long)fn, 4))
		return -ENOENT;
	for (i = 0; i < 32; i++) {
		u32 w = 0;

		if (!uv_rd_insn_safe(fn, i, &w))
			return -EFAULT;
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

	mutex_lock(&uv_override_mutex);
	if (!READ_ONCE(uv_initialized) || READ_ONCE(uv_bypass) || atomic_read(&uv_exiting)) {
		mutex_unlock(&uv_override_mutex);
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
		mutex_unlock(&uv_override_mutex);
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
	mutex_unlock(&uv_override_mutex);
}

static int uv_apply_set(const char *val, const struct kernel_param *kp)
{
	int v;

	if (kstrtoint(val, 10, &v))
		return -EINVAL;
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

	mutex_lock(&uv_override_mutex);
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
	mutex_unlock(&uv_override_mutex);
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
		pr_info("uvctl: resume=1 (hooks active, vs=%d term=%d)\n",
			READ_ONCE(uv_target_mv), READ_ONCE(uv_term_mv));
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
MODULE_PARM_DESC(resume, "1=enable hooks & override, 0=bypass & clear (defaults to 0 on load)");

/* 参数：adsp_write（经虚拟电量计主动写入终止电压，严格限制 2400~4500mV） */
static int uv_adsp_write_set(const char *val, const struct kernel_param *kp)
{
	int v, rc;
	void *dev, *set_addr;

	if (atomic_read(&uv_exiting))
		return -ENODEV;
	if (!READ_ONCE(uv_initialized))
		return -EAGAIN;
	if (kstrtoint(val, 10, &v))
		return -EINVAL;
	if (v == 0)
		return 0;
	if (v < UV_TERM_MV_FLOOR || v > 4500)
		return -EINVAL;

	dev = READ_ONCE(uv_dev);
	set_addr = READ_ONCE(uv_set_addr);
	if (!kaddr_valid((unsigned long)dev) || !kaddr_valid((unsigned long)set_addr))
		return -EAGAIN;
	if (!uv_busy_trylock(&uv_adsp_write_busy))
		return -EBUSY;
	mutex_lock(&uv_adsp_write_mutex);
	if (!READ_ONCE(uv_initialized) || atomic_read(&uv_exiting)) {
		mutex_unlock(&uv_adsp_write_mutex);
		uv_busy_unlock(&uv_adsp_write_busy);
		return -ENODEV;
	}

	WRITE_ONCE(uv_self_write_task, current);
	if (cur_set_ptr)
		rc = uv_call_setter_ptr(dev, &v, set_addr);
	else
		rc = uv_call_setter_val(dev, v, set_addr);
	WRITE_ONCE(uv_self_write_task, NULL);
	mutex_unlock(&uv_adsp_write_mutex);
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
MODULE_PARM_DESC(adsp_write, "write deep_term_volt via virtual gauge (2400~4500 mV)");

static bool uv_adsp_debug;
module_param_named(adsp_debug, uv_adsp_debug, bool, 0644);
MODULE_PARM_DESC(adsp_debug, "1 = print adsp_read diagnostics");

/* 参数：adsp_read（经虚拟电量计直读硬件当前终止电压） */
static int uv_adsp_read_set(const char *val, const struct kernel_param *kp)
{
	int out = 0, rc;
	void *dev, *get_addr;

	if (atomic_read(&uv_exiting)) {
		WRITE_ONCE(uv_adsp_raw, 0);
		return -ENODEV;
	}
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
	mutex_lock(&uv_adsp_read_mutex);
	if (!READ_ONCE(uv_initialized) || atomic_read(&uv_exiting)) {
		mutex_unlock(&uv_adsp_read_mutex);
		uv_busy_unlock(&uv_adsp_read_busy);
		return -ENODEV;
	}

	WRITE_ONCE(uv_self_read_task, current);
	rc = uv_call_getter(dev, &out, get_addr);
	WRITE_ONCE(uv_self_read_task, NULL);
	mutex_unlock(&uv_adsp_read_mutex);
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
			int probe = 0;

			if (!(ptr & 3) && uv_rd_safe(&probe, (const void *)ptr, sizeof(probe)))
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
			int probe = 0;

			if (!(ptr & 3) && uv_rd_safe(&probe, (const void *)ptr, sizeof(probe)))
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

	find_fn = uv_resolve_sym("oplus_chg_v2:find_votable", "find_votable");
	ov_fn   = uv_resolve_sym("oplus_chg_v2:vote_override", "vote_override");
	if (kaddr_valid((unsigned long)find_fn))
		WRITE_ONCE(uv_find_votable_fn, find_fn);
	if (kaddr_valid((unsigned long)ov_fn))
		WRITE_ONCE(uv_vote_override_fn, ov_fn);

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

	pr_info("uvctl: op15 ready (bypass=%d, comm+%#x w%d, show+%#x, vg_get+%#x x%d, ABI=%s)\n",
		READ_ONCE(uv_bypass), cur_comm_get_off, cur_comm_get_reg, cur_show_off,
		cur_vg_get_off, cur_vg_get_ptr_reg,
		cur_set_ptr ? "(dev,int*)" : "(dev,int)");
	return 0;

err_fail:
	pr_err("uvctl: kprobe registration failed rc=%d -- rolling back registered probes\n", ret);
	uv_unregister_all();
	return ret;
}

static void __exit uvctl_exit(void)
{
	atomic_set(&uv_exiting, 1);
	WRITE_ONCE(uv_initialized, false);
	WRITE_ONCE(uv_bypass, 1);

	/* 睡眠等待全部在途 ADSP Glink IPC 与 votable 覆写完整返回，杜绝模块代码页卸载 UAF */
	mutex_lock(&uv_adsp_write_mutex);
	mutex_unlock(&uv_adsp_write_mutex);
	mutex_lock(&uv_adsp_read_mutex);
	mutex_unlock(&uv_adsp_read_mutex);
	mutex_lock(&uv_override_mutex);
	mutex_unlock(&uv_override_mutex);

	uv_unregister_all();
	uv_override_clear();
	pr_info("uvctl: unloaded\n");
}

module_init(uvctl_init);
module_exit(uvctl_exit);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("aapplle / OP15Charge");
MODULE_DESCRIPTION("OnePlus 15 (SM8850 GKI 6.12) standalone shutdown & ADSP QBG deep_term_volt control module");
MODULE_VERSION("13.0-op15");
