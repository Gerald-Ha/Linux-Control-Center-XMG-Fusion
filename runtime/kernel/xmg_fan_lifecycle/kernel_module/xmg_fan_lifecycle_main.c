// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani
/*
 * xmg_fan_lifecycle - productive XMG FUSION E24 fan lifecycle kernel module.
 *
 * Separate from the bounded research candidate and protected recovery bundle.
 * Loading performs only DMI/ACPI fingerprint checks and creates root-only
 * sysfs; it performs NO ECRR/ECRW and never activates ownership/custom mode.
 * Userspace (systemd service) must explicitly send an activated profile with
 * a session token and bounded lease; periodic authenticated heartbeats renew
 * the lease after fresh hardware verification. Missing heartbeat triggers
 * kernel-side retained-table restoration to firmware automatic control.
 */
#include <linux/acpi.h>
#include <linux/delay.h>
#include <linux/dmi.h>
#include <linux/errno.h>
#include <linux/init.h>
#include <linux/jiffies.h>
#include <linux/kernel.h>
#include <linux/kobject.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/reboot.h>
#include <linux/suspend.h>
#include <linux/mutex.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/workqueue.h>

#include "../xmg_product_lifecycle_core.h"

#define XMG_INOU_HID "INOU0000"
#define XMG_TARGET_VENDOR "SchenkerTechnologiesGmbH"
#define XMG_TARGET_PRODUCT "XMG FUSION (E24)"
#define XMG_TARGET_SKU "XFU15E24"
#define XMG_TARGET_BOARD_VENDOR "NB02"
#define XMG_TARGET_BOARD "GM5IXxA"
#define XMG_TARGET_BIOS "N.1.07A08"
#define XMG_TARGET_BIOS_DATE "11/06/2024"
#define XMG_TARGET_EC "1.23"
#define XLP_WRITE_SETTLE_US 6000
/* ACPI ECRR/ECRW can transiently fail right after a large EC write burst
 * (observed during cold boot / hibernate resume entry verification). Bounded
 * same-operation retries keep validated readback/rollback from faulting on a
 * single transient EC failure without weakening any mismatch/range checks. */
#define LP_ECRR_ATTEMPTS 5
#define LP_ECRW_ATTEMPTS 3
#define LP_EC_RETRY_DELAY_US 2000

struct xmg_fan_lifecycle_dev {
	struct mutex lock;
	struct mutex control_gate;
	struct acpi_device *adev;
	struct kobject *kobj;
	struct delayed_work watchdog_work;
	struct delayed_work resume_check_work;
	struct xlp core;
	bool shutting_down;
};

static struct xmg_fan_lifecycle_dev lpd;

static bool lp_dmi_matches(int field, const char *expected, const char *label)
{
	const char *value = dmi_get_system_info(field);
	if (!value || strcmp(value, expected) != 0) {
		pr_err("xmg_fan_lifecycle: DMI mismatch %s\n", label);
		return false;
	}
	return true;
}

static bool lp_hardware_compatible(void)
{
	bool ok = true;
	ok &= lp_dmi_matches(DMI_SYS_VENDOR, XMG_TARGET_VENDOR, "sys_vendor");
	ok &= lp_dmi_matches(DMI_PRODUCT_NAME, XMG_TARGET_PRODUCT, "product_name");
	ok &= lp_dmi_matches(DMI_PRODUCT_SKU, XMG_TARGET_SKU, "product_sku");
	ok &= lp_dmi_matches(DMI_BOARD_VENDOR, XMG_TARGET_BOARD_VENDOR, "board_vendor");
	ok &= lp_dmi_matches(DMI_BOARD_NAME, XMG_TARGET_BOARD, "board_name");
	ok &= lp_dmi_matches(DMI_BIOS_VERSION, XMG_TARGET_BIOS, "bios_version");
	ok &= lp_dmi_matches(DMI_BIOS_DATE, XMG_TARGET_BIOS_DATE, "bios_date");
	ok &= lp_dmi_matches(DMI_EC_FIRMWARE_RELEASE, XMG_TARGET_EC, "ec_firmware_release");
	return ok;
}

static bool lp_write_reg_allowed(uint16_t addr)
{
	if (addr == XMG_CAND_REG_OWNERSHIP || addr == XMG_CAND_REG_MODE ||
	    addr == XMG_CAND_REG_SPLIT)
		return true;
	/* Fan Boost: only the verified 0x0751 bit6 RMW path may write this
	 * register, and lp_ecrw() restricts the value to the exact known
	 * baseline/boost bytes below. */
	if (addr == 0x0751u)
		return true;
	return addr >= XMG_CAND_TABLE_BASE &&
	       addr < XMG_CAND_TABLE_BASE + XMG_CAND_TABLE_LEN;
}

static bool lp_read_reg_allowed(uint16_t addr)
{
	if (lp_write_reg_allowed(addr))
		return true;
	switch (addr) {
	case 0x0751u: /* ctrl baseline / Fan Boost control */
	case 0x0765u: /* support1 (FanBoost support bit7) */
	case 0x0767u: /* trigger (read-only; never written) */
	case 0x0768u: /* status (read-only; never written) */
	case 0x078eu: /* support baseline */
	case 0x043eu: /* EC temperature raw */
	case 0x044fu: /* EC GPU temperature candidate raw */
	case 0x0464u: /* primary RPM high */
	case 0x0465u: /* primary RPM low */
	case 0x046cu: /* secondary RPM high */
	case 0x046du: /* secondary RPM low */
	case 0x075bu: /* primary PWM raw */
	case 0x075cu: /* secondary PWM raw */
		return true;
	default:
		return false;
	}
}

static int lp_ecrr(void *ctx, uint16_t addr, uint8_t *out)
{
	struct xmg_fan_lifecycle_dev *d = ctx;
	union acpi_object arg;
	struct acpi_object_list args;
	unsigned long long val = 0;
	acpi_status status;
	unsigned int attempt;

	if (!d || !d->adev || !out || !lp_read_reg_allowed(addr))
		return -EINVAL;
	arg.type = ACPI_TYPE_INTEGER;
	arg.integer.value = addr;
	args.count = 1;
	args.pointer = &arg;
	for (attempt = 0; attempt < LP_ECRR_ATTEMPTS; attempt++) {
		val = 0;
		status = acpi_evaluate_integer(d->adev->handle, "ECRR", &args, &val);
		if (ACPI_SUCCESS(status) && val <= 0xff) {
			*out = (uint8_t)val;
			return 0;
		}
		if (attempt + 1u < LP_ECRR_ATTEMPTS)
			usleep_range(LP_EC_RETRY_DELAY_US, LP_EC_RETRY_DELAY_US + 500u);
	}
	return -EIO;
}

static int lp_ecrw(void *ctx, uint16_t addr, uint8_t value)
{
	struct xmg_fan_lifecycle_dev *d = ctx;
	union acpi_object args_arr[2];
	struct acpi_object_list args;
	acpi_status status;

	if (!d || !d->adev || !lp_write_reg_allowed(addr))
		return -EINVAL;
	/* Fan Boost native path: only exact verified baseline (bit6 off) or
	 * baseline|bit6 (bit6 on) may ever be written to 0x0751. */
	if (addr == 0x0751u &&
	    (value != XMG_CAND_CTRL_BASELINE &&
	     value != (uint8_t)(XMG_CAND_CTRL_BASELINE | 0x40u)))
		return -EINVAL;
	if (addr == XMG_CAND_REG_OWNERSHIP &&
	    value != 0x00u && value != 0x01u && value != 0x04u && value != 0x05u)
		return -EINVAL;
	if (addr == XMG_CAND_REG_MODE &&
	    value != XMG_CAND_MODE_DISABLED && value != XMG_CAND_MODE_CUSTOM)
		return -EINVAL;
	if (addr == XMG_CAND_REG_SPLIT &&
	    !xmg_cand_split_rest_valid(value) && !xmg_cand_split_enabled_valid(value))
		return -EINVAL;
	args_arr[0].type = ACPI_TYPE_INTEGER;
	args_arr[0].integer.value = addr;
	args_arr[1].type = ACPI_TYPE_INTEGER;
	args_arr[1].integer.value = value;
	args.count = 2;
	args.pointer = args_arr;
	for (unsigned int attempt = 0; attempt < LP_ECRW_ATTEMPTS; attempt++) {
		status = acpi_evaluate_object(d->adev->handle, "ECRW", &args, NULL);
		if (ACPI_SUCCESS(status)) {
			usleep_range(XLP_WRITE_SETTLE_US, XLP_WRITE_SETTLE_US + 1000);
			return 0;
		}
		if (attempt + 1u < LP_ECRW_ATTEMPTS)
			usleep_range(LP_EC_RETRY_DELAY_US, LP_EC_RETRY_DELAY_US + 500u);
	}
	return -EIO;
}

static uint64_t lp_monotonic_ms(void *ctx)
{
	(void)ctx;
	return ktime_get_ns() / 1000000ULL;
}

static int lp_watchdog_arm(void *ctx, unsigned int timeout_ms)
{
	struct xmg_fan_lifecycle_dev *d = ctx;
	if (!d || timeout_ms < 100u || timeout_ms > XLP_LEASE_MAX_MS)
		return -EINVAL;
	mod_delayed_work(system_wq, &d->watchdog_work, msecs_to_jiffies(timeout_ms));
	return 0;
}

static void lp_sleep_us(void *ctx, unsigned int usec)
{
	(void)ctx;
	usleep_range(usec, usec + 1000u);
}

static bool lp_module_get(void *ctx)
{
	(void)ctx;
	return try_module_get(THIS_MODULE);
}

static void lp_module_put(void *ctx)
{
	(void)ctx;
	module_put(THIS_MODULE);
}

static const struct xlp_ops LP_OPS = {
	.ecrr = lp_ecrr,
	.ecrw = lp_ecrw,
	.watchdog_arm = lp_watchdog_arm,
	.module_get = lp_module_get,
	.module_put = lp_module_put,
	.monotonic_ms = lp_monotonic_ms,
	.sleep_us = lp_sleep_us,
};

static void lp_watchdog_work_fn(struct work_struct *work)
{
	struct delayed_work *dw = to_delayed_work(work);
	struct xmg_fan_lifecycle_dev *d = container_of(dw, struct xmg_fan_lifecycle_dev,
								 watchdog_work);
	const char *code = "watchdog_not_active";
	mutex_lock(&d->lock);
	if (d->shutting_down) {
		code = "shutdown";
	} else {
		xlp_watchdog_expired(&d->core, &code);
	}
	mutex_unlock(&d->lock);
}

static void lp_resume_check_work_fn(struct work_struct *work)
{
	struct delayed_work *dw = to_delayed_work(work);
	struct xmg_fan_lifecycle_dev *d = container_of(dw, struct xmg_fan_lifecycle_dev,
								 resume_check_work);
	const char *code = "";
	bool reschedule = false;
	unsigned int interval_ms = XLP_RESUME_CHECK_INTERVAL_MS;
	int r = 1;

	mutex_lock(&d->control_gate);
	mutex_lock(&d->lock);
	if (!d->shutting_down && d->core.resume_pending)
		r = xlp_resume_check_step(&d->core, &code);
	if (!d->shutting_down && r == 0 && d->core.resume_pending)
		reschedule = true;
	if (d->core.resume_interval_ms)
		interval_ms = (unsigned int)d->core.resume_interval_ms;
	mutex_unlock(&d->lock);
	mutex_unlock(&d->control_gate);
	if (reschedule) {
		mod_delayed_work(system_wq, &d->resume_check_work,
				 msecs_to_jiffies(interval_ms));
		return;
	}
	if (r > 0)
		pr_info("xmg_fan_lifecycle: resume_pending complete state=%s code=%s hardware_auto_verified=%u checks=%u\n",
			xlp_state_name(d->core.state), d->core.last_code,
			d->core.hardware_auto_verified ? 1u : 0u,
			d->core.resume_checks_attempted);
	else
		pr_err("xmg_fan_lifecycle: resume_pending FAILED state=%s code=%s checks=%u\n",
		       xlp_state_name(d->core.state), d->core.last_code,
		       d->core.resume_checks_attempted);
}

static int lp_format_status(struct xmg_fan_lifecycle_dev *d, char *buf, size_t size)
{
	struct xlp *c = &d->core;
	struct xlp_telemetry t;
	struct xlp_boost_status bs;
	uint64_t now = 0, remaining = 0;
	const char *tel_code = "telemetry_read_error";

	memset(&t, 0, sizeof(t));
	memset(&bs, 0, sizeof(bs));
	(void)xlp_read_telemetry(c, &t);
	if (xlp_read_boost_status(c, &bs) != 0)
		memset(&bs, 0, sizeof(bs));
	if (c->ops && c->ops->monotonic_ms)
		now = c->ops->monotonic_ms(c->ctx);
	if (c->session_active && c->lease_armed && c->lease_deadline_ms > now)
		remaining = c->lease_deadline_ms - now;
	else if (c->session_active && c->lease_armed)
		remaining = 0;
	tel_code = t.valid ? "ok" : "unavailable";
	return scnprintf(buf, size,
		"state=%s\n"
		"last_code=%s\n"
		"session_active=%u\n"
		"lease_armed=%u\n"
		"lease_timeout_ms=%u\n"
		"lease_deadline_ms=%llu\n"
		"lease_remaining_ms=%llu\n"
		"heartbeat_seq=%llu\n"
		"heartbeat_accepts=%llu\n"
		"heartbeat_rejects=%llu\n"
		"lease_expiry_calls=%llu\n"
		"stale_callbacks=%llu\n"
		"restore_successes=%llu\n"
		"restore_failures=%llu\n"
		"monitor_thermal_warn_streak=%u\n"
		"monitor_stall_streak=%u\n"
		"monitor_hazard_events=%llu\n"
		"last_hazard=%s\n"
		"active_profile=%s\n"
		"retained_profile=%s\n"
		"entry_kind=%s\n"
		"module_ref_held=%u\n"
		"release_ref_pending=%u\n"
		"fault_requires_review=%u\n"
		"fault_reason=%s\n"
		"hardware_auto_verified=%u\n"
		"watchdog_claimed=%u\n"
		"power_transition_prepared=%u\n"
		"pm_phase=%s\n"
		"pm_userspace_prepared=%u\n"
		"pm_kernel_transition_started=%u\n"
		"pm_pre_suspend_clean_idle=%u\n"
		"activation_blocked=%u\n"
		"resume_pending=%u\n"
		"resume_checks_attempted=%u\n"
		"resume_checks_max=%u\n"
		"pm_transition_generation=%llu\n"
		"pm_last_from_custom=%u\n"
		"pm_last_custom_profile=%s\n"
		"total_ecrw_writes=%llu\n"
		"kernel_ecrw_attempts=%llu\n"
		"kernel_ecrw_successes=%llu\n"
		"telemetry_status=%s\n"
		"ec_temp_raw=%u\n"
		"ec_gpu_candidate_raw=%u\n"
		"pwm_primary=%u\n"
		"pwm_secondary=%u\n"
		"rpm_primary=%u\n"
		"rpm_secondary=%u\n"
		"boost_telemetry_status=%s\n"
		"boost_active=%u\n"
		"boost_consistent=%u\n"
		"boost_control_raw=0x%02x\n"
		"boost_status_raw=0x%02x\n"
		"boost_trigger_raw=0x%02x\n",
		xlp_state_name(c->state), c->last_code,
		c->session_active ? 1u : 0u, c->lease_armed ? 1u : 0u,
		c->lease_timeout_ms, (unsigned long long)c->lease_deadline_ms,
		(unsigned long long)remaining, c->heartbeat_seq,
		c->heartbeat_accepts, c->heartbeat_rejects,
		c->lease_expiry_calls, c->stale_callbacks,
		c->restore_successes, c->restore_failures,
		c->monitor_thermal_warn_streak, c->monitor_stall_streak,
		c->monitor_hazard_events, c->last_hazard,
		c->active_profile, c->retained_profile,
		xlp_entry_kind_name(c->entry_kind),
		c->module_ref_held ? 1u : 0u, c->release_ref_pending ? 1u : 0u,
		c->fault_requires_review ? 1u : 0u, c->fault_reason,
		c->hardware_auto_verified ? 1u : 0u, c->watchdog_claimed ? 1u : 0u,
		c->power_transition_prepared ? 1u : 0u,
		xlp_pm_phase_name(c->pm_phase),
		c->pm_phase == XLP_PM_PHASE_USERSPACE_PREPARED ? 1u : 0u,
		c->pm_phase == XLP_PM_PHASE_KERNEL_PM_ACTIVE ? 1u : 0u,
		c->pm_pre_suspend_clean_idle ? 1u : 0u,
		c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED ? 1u : 0u,
		c->resume_pending ? 1u : 0u,
		c->resume_checks_attempted, c->resume_checks_max,
		(unsigned long long)c->pm_transition_generation,
		c->pm_last_from_custom ? 1u : 0u, c->pm_last_custom_profile,
		c->total_ecrw_writes, c->kernel_ecrw_attempts, c->kernel_ecrw_successes,
		tel_code, t.ec_temp_raw, t.ec_gpu_candidate_raw,
		t.pwm_primary, t.pwm_secondary, t.rpm_primary, t.rpm_secondary,
		bs.valid ? "ok" : "unavailable",
		bs.control_bit6 ? 1u : 0u, bs.consistent ? 1u : 0u,
		bs.control_raw, bs.status_raw, bs.trigger_raw);
}

/* Prepare regular power transitions: restore retained automatic control
 * before suspend/hibernate/reboot and cancel pending delayed work outside the
 * controller mutex. Returns true only when the module is not left actively
 * controlling custom hardware (or is already idle). Never auto-applies a
 * profile on resume/boot. */
static bool lp_prepare_power_transition_locked(const char *context)
{
	bool cancel_after = false;
	bool ok = false;
	const char *code = "";

	mutex_lock(&lpd.control_gate);
	mutex_lock(&lpd.lock);
	if (lpd.shutting_down) {
		mutex_unlock(&lpd.lock);
		mutex_unlock(&lpd.control_gate);
		return true;
	}
	ok = xlp_prepare_power_transition(&lpd.core, &code);
	cancel_after = lpd.core.post_cancel_required;
	mutex_unlock(&lpd.lock);
	if (cancel_after) {
		cancel_delayed_work_sync(&lpd.watchdog_work);
		mutex_lock(&lpd.lock);
		xlp_finish_cancel(&lpd.core, &code);
		mutex_unlock(&lpd.lock);
	}
	mutex_lock(&lpd.lock);
	if (ok && (!lpd.core.power_transition_prepared ||
		   !lpd.core.pm_pre_suspend_clean_idle ||
		   lpd.core.module_ref_held || lpd.core.lease_armed ||
		   lpd.core.session_active || lpd.core.fault_requires_review ||
		   lpd.core.state == XLP_STATE_FAULT_SAFE))
		ok = false;
	mutex_unlock(&lpd.lock);
	mutex_unlock(&lpd.control_gate);
	if (ok)
		pr_info("xmg_fan_lifecycle: %s prepare state=%s code=%s module_ref=%u clean_idle=%u pm_phase=%s\n",
			context, xlp_state_name(lpd.core.state), lpd.core.last_code,
			lpd.core.module_ref_held ? 1u : 0u,
			lpd.core.pm_pre_suspend_clean_idle ? 1u : 0u,
			xlp_pm_phase_name(lpd.core.pm_phase));
	else
		pr_err("xmg_fan_lifecycle: %s prepare FAILED state=%s code=%s module_ref=%u clean_idle=%u pm_phase=%s\n",
		       context, xlp_state_name(lpd.core.state), lpd.core.last_code,
		       lpd.core.module_ref_held ? 1u : 0u,
		       lpd.core.pm_pre_suspend_clean_idle ? 1u : 0u,
		       xlp_pm_phase_name(lpd.core.pm_phase));
	return ok;
}

static void lp_complete_power_transition_locked(const char *context)
{
	const char *code = "";
	bool ok;
	bool resume_pending;
	unsigned int interval_ms;

	mutex_lock(&lpd.control_gate);
	mutex_lock(&lpd.lock);
	if (lpd.shutting_down) {
		mutex_unlock(&lpd.lock);
		mutex_unlock(&lpd.control_gate);
		return;
	}
	ok = xlp_complete_power_transition(&lpd.core, &code);
	resume_pending = lpd.core.resume_pending;
	interval_ms = lpd.core.resume_interval_ms ?
		(unsigned int)lpd.core.resume_interval_ms : XLP_RESUME_CHECK_INTERVAL_MS;
	mutex_unlock(&lpd.lock);
	mutex_unlock(&lpd.control_gate);
	if (resume_pending) {
		pr_info("xmg_fan_lifecycle: %s resume_pending state=%s code=%s check=%u/%u\n",
			context, xlp_state_name(lpd.core.state), lpd.core.last_code,
			lpd.core.resume_checks_attempted, lpd.core.resume_checks_max);
		mod_delayed_work(system_wq, &lpd.resume_check_work,
				 msecs_to_jiffies(interval_ms));
	} else if (ok)
		pr_info("xmg_fan_lifecycle: %s complete state=%s code=%s hardware_auto_verified=%u\n",
			context, xlp_state_name(lpd.core.state), lpd.core.last_code,
			lpd.core.hardware_auto_verified ? 1u : 0u);
	else
		pr_err("xmg_fan_lifecycle: %s complete FAILED state=%s code=%s\n",
		       context, xlp_state_name(lpd.core.state), lpd.core.last_code);
}

static int lp_pm_notifier_call(struct notifier_block *nb, unsigned long action,
			       void *data)
{
	(void)nb;
	(void)data;
	switch (action) {
	case PM_SUSPEND_PREPARE:
	case PM_HIBERNATION_PREPARE:
	case PM_RESTORE_PREPARE:
		return lp_prepare_power_transition_locked("power_transition") ?
		       NOTIFY_OK : NOTIFY_BAD;
	case PM_POST_SUSPEND:
	case PM_POST_HIBERNATION:
	case PM_POST_RESTORE:
		/* Resume/abort/failed image restore: never auto-apply. Complete a
		 * prepared transition only after fresh read-only automatic hardware
		 * verification; on failed fresh verification the prepared lock remains
		 * and fault state blocks new activation until explicit review. */
		lp_complete_power_transition_locked("resume_or_abort_post");
		return NOTIFY_OK;
	default:
		return NOTIFY_DONE;
	}
}

static struct notifier_block lp_pm_nb = {
	.notifier_call = lp_pm_notifier_call,
};

static int lp_reboot_notifier_call(struct notifier_block *nb, unsigned long action,
				   void *data)
{
	(void)nb;
	(void)data;
	switch (action) {
	case SYS_RESTART:
	case SYS_HALT:
	case SYS_POWER_OFF:
		(void)lp_prepare_power_transition_locked("reboot_poweroff");
		break;
	default:
		break;
	}
	return NOTIFY_OK;
}

static struct notifier_block lp_reboot_nb = {
	.notifier_call = lp_reboot_notifier_call,
};

static ssize_t status_show(struct kobject *kobj, struct kobj_attribute *attr,
			   char *buf)
{
	static char tmp[4096];
	int n;

	mutex_lock(&lpd.lock);
	n = lp_format_status(&lpd, tmp, sizeof(tmp));
	if (n < 0) {
		mutex_unlock(&lpd.lock);
		return n;
	}
	n = sysfs_emit(buf, "%s", tmp);
	mutex_unlock(&lpd.lock);
	return n;
}

static ssize_t control_store(struct kobject *kobj, struct kobj_attribute *attr,
			     const char *buf, size_t count)
{
	char cmd[32], arg[768];
	const char *code = "invalid";
	bool cancel_after;
	size_t i = 0, j = 0;
	int cr;

	if (!buf || count == 0 || count > 1024)
		return -EINVAL;
	{
		size_t k;
		bool seen_nl = false;
		for (k = 0; k < count; k++) {
			if (buf[k] == '\0')
				return -EINVAL;
			if (buf[k] == '\n' || buf[k] == '\r') {
				if (seen_nl)
					return -EINVAL;
				seen_nl = true;
			} else if (seen_nl && buf[k] != ' ' && buf[k] != '\t') {
				return -EINVAL;
			}
		}
	}
	while (i < count && (buf[i] == ' ' || buf[i] == '\t'))
		i++;
	while (i < count && buf[i] != ' ' && buf[i] != '\t' &&
	       buf[i] != '\n' && buf[i] != '\r') {
		if (j >= sizeof(cmd) - 1)
			return -EINVAL;
		cmd[j++] = buf[i++];
	}
	cmd[j] = '\0';
	if (j == 0)
		return -EINVAL;
	while (i < count && (buf[i] == ' ' || buf[i] == '\t'))
		i++;
	j = 0;
	while (i < count && buf[i] != '\n' && buf[i] != '\r') {
		if (j >= sizeof(arg) - 1)
			return -EINVAL;
		arg[j++] = buf[i++];
	}
	while (j > 0 && (arg[j - 1] == ' ' || arg[j - 1] == '\t'))
		j--;
	arg[j] = '\0';

	mutex_lock(&lpd.control_gate);
	mutex_lock(&lpd.lock);
	if (lpd.shutting_down) {
		mutex_unlock(&lpd.lock);
		mutex_unlock(&lpd.control_gate);
		return -ENODEV;
	}
	cr = xlp_command(&lpd.core, cmd, arg, &code);
	if (cr < 0) {
		mutex_unlock(&lpd.lock);
		mutex_unlock(&lpd.control_gate);
		return -EINVAL;
	}
	cancel_after = lpd.core.post_cancel_required;
	mutex_unlock(&lpd.lock);
	if (cancel_after) {
		cancel_delayed_work_sync(&lpd.watchdog_work);
		mutex_lock(&lpd.lock);
		xlp_finish_cancel(&lpd.core, &code);
		mutex_unlock(&lpd.lock);
	}
	if (strcmp(cmd, "power_transition_prepare") == 0 ||
	    strcmp(cmd, "power_transition_cancel") == 0)
		pr_info("xmg_fan_lifecycle: command %s state=%s code=%s module_ref=%u clean_idle=%u prepared=%u pm_phase=%s\n",
			cmd, xlp_state_name(lpd.core.state), lpd.core.last_code,
			lpd.core.module_ref_held ? 1u : 0u,
			lpd.core.pm_pre_suspend_clean_idle ? 1u : 0u,
			lpd.core.power_transition_prepared ? 1u : 0u,
			xlp_pm_phase_name(lpd.core.pm_phase));
	mutex_unlock(&lpd.control_gate);
	return count;
}

static struct kobj_attribute control_attr = __ATTR(control, 0200, NULL, control_store);
static struct kobj_attribute status_attr = __ATTR(status, 0444, status_show, NULL);

static struct attribute *lp_attrs[] = {
	&control_attr.attr,
	&status_attr.attr,
	NULL,
};

static const struct attribute_group lp_group = {
	.attrs = lp_attrs,
};

static int __init xmg_fan_lifecycle_init(void)
{
	struct acpi_device *adev;
	int ret;

	mutex_init(&lpd.lock);
	mutex_init(&lpd.control_gate);
	INIT_DELAYED_WORK(&lpd.watchdog_work, lp_watchdog_work_fn);
	INIT_DELAYED_WORK(&lpd.resume_check_work, lp_resume_check_work_fn);
	lpd.shutting_down = false;
	xlp_init(&lpd.core, &LP_OPS, &lpd);

	if (!lp_hardware_compatible()) {
		pr_err("xmg_fan_lifecycle: refusing unknown hardware/firmware (no EC access)\n");
		return -ENODEV;
	}
	adev = acpi_dev_get_first_match_dev(XMG_INOU_HID, NULL, -1);
	if (!adev) {
		pr_err("xmg_fan_lifecycle: ACPI %s not found (no EC access)\n", XMG_INOU_HID);
		return -ENODEV;
	}
	lpd.adev = adev;
	lpd.kobj = kobject_create_and_add("xmg_fan_lifecycle", kernel_kobj);
	if (!lpd.kobj) {
		ret = -ENOMEM;
		goto err_put_adev;
	}
	ret = sysfs_create_group(lpd.kobj, &lp_group);
	if (ret) {
		kobject_put(lpd.kobj);
		lpd.kobj = NULL;
		goto err_put_adev;
	}
	ret = register_pm_notifier(&lp_pm_nb);
	if (ret) {
		pr_err("xmg_fan_lifecycle: register_pm_notifier failed %d\n", ret);
		sysfs_remove_group(lpd.kobj, &lp_group);
		kobject_put(lpd.kobj);
		lpd.kobj = NULL;
		goto err_put_adev;
	}
	ret = register_reboot_notifier(&lp_reboot_nb);
	if (ret) {
		pr_err("xmg_fan_lifecycle: register_reboot_notifier failed %d\n", ret);
		unregister_pm_notifier(&lp_pm_nb);
		sysfs_remove_group(lpd.kobj, &lp_group);
		kobject_put(lpd.kobj);
		lpd.kobj = NULL;
		goto err_put_adev;
	}
	pr_info("xmg_fan_lifecycle: ready loaded_automatic (no ECRR/ECRW on load; ownership/custom not activated; unverified until verify_automatic)\n");
	return 0;

err_put_adev:
	acpi_dev_put(adev);
	lpd.adev = NULL;
	return ret;
}

static void __exit xmg_fan_lifecycle_exit(void)
{
	bool ref_held;

	mutex_lock(&lpd.lock);
	lpd.shutting_down = true;
	ref_held = lpd.core.module_ref_held;
	mutex_unlock(&lpd.lock);
	unregister_reboot_notifier(&lp_reboot_nb);
	unregister_pm_notifier(&lp_pm_nb);
	if (lpd.kobj) {
		sysfs_remove_group(lpd.kobj, &lp_group);
		kobject_put(lpd.kobj);
		lpd.kobj = NULL;
	}
	cancel_delayed_work_sync(&lpd.resume_check_work);
	cancel_delayed_work_sync(&lpd.watchdog_work);
	if (lpd.adev) {
		acpi_dev_put(lpd.adev);
		lpd.adev = NULL;
	}
	if (ref_held)
		pr_err("xmg_fan_lifecycle: unloaded with unexpected module_ref_held (should be prevented by self-reference)\n");
	else
		pr_info("xmg_fan_lifecycle: unloaded idle (no hardware access on removal)\n");
}

module_init(xmg_fan_lifecycle_init);
module_exit(xmg_fan_lifecycle_exit);

MODULE_AUTHOR("Gerald Hasani");
MODULE_DESCRIPTION("XMG FUSION E24 fan lifecycle controller");
MODULE_LICENSE("GPL");
