/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/* Productive XMG fan lifecycle core; host-testable, injected EC/clock ops. */
#include "xmg_product_lifecycle_core.h"

#include <string.h>
#ifndef __KERNEL__
#include <stdio.h>
#endif
#include "../../tools/p2a_ownership/p2d_fan_table_state.h"

static void set_code(struct xlp *c, const char *s)
{
	size_t n;
	if (!c)
		return;
	if (!s)
		s = "unknown";
	n = 0;
	while (n < sizeof(c->last_code) - 1u && s[n])
		n++;
	memmove(c->last_code, s, n);
	c->last_code[n] = '\0';
}

static bool ownership_inactive_raw(uint8_t raw)
{
	return raw == 0x00u || raw == 0x04u;
}

static bool ownership_active_raw(uint8_t raw)
{
	return raw == 0x01u || raw == 0x05u;
}

static bool token_valid(const char *s)
{
	unsigned int i = 0;
	if (!s)
		return false;
	while (s[i]) {
		char ch = s[i];
		bool hex = (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f') ||
			   (ch >= 'A' && ch <= 'F');
		if (!hex)
			return false;
		i++;
		if (i > 64u)
			return false;
	}
	return i >= 8u;
}

static bool parse_u64_dec(const char *s, uint64_t *out)
{
	uint64_t v = 0;
	unsigned int digits = 0;
	if (!s || !out || !*s)
		return false;
	while (*s) {
		if (*s < '0' || *s > '9')
			return false;
		if (v > ((~(uint64_t)0) - 9u) / 10u)
			return false;
		v = v * 10u + (uint64_t)(*s - '0');
		digits++;
		s++;
	}
	if (!digits)
		return false;
	*out = v;
	return true;
}

static bool parse_table_hex(const char *hex, uint8_t out[XMG_CAND_TABLE_LEN])
{
	unsigned int i;
	bool nonzero = false;
	if (!hex || strlen(hex) != (size_t)(XMG_CAND_TABLE_LEN * 2u))
		return false;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		char a = hex[2 * i], b = hex[2 * i + 1];
		uint8_t hi, lo;
		if (a >= '0' && a <= '9') hi = (uint8_t)(a - '0');
		else if (a >= 'a' && a <= 'f') hi = (uint8_t)(a - 'a' + 10);
		else if (a >= 'A' && a <= 'F') hi = (uint8_t)(a - 'A' + 10);
		else return false;
		if (b >= '0' && b <= '9') lo = (uint8_t)(b - '0');
		else if (b >= 'a' && b <= 'f') lo = (uint8_t)(b - 'a' + 10);
		else if (b >= 'A' && b <= 'F') lo = (uint8_t)(b - 'A' + 10);
		else return false;
		out[i] = (uint8_t)((hi << 4) | lo);
		if (out[i] != 0)
			nonzero = true;
	}
	return nonzero;
}

struct xlp_hw_snapshot {
	uint8_t ownership;
	uint8_t mode;
	uint8_t split;
	uint8_t ctrl;
	uint8_t support;
	uint8_t table[XMG_CAND_TABLE_LEN];
	bool table_zero;
	const char *known_profile;
};

static int xlp_read_hw_snapshot(struct xlp *c, struct xlp_hw_snapshot *s)
{
	unsigned int i;
	if (!c || !c->ops || !c->ops->ecrr || !s)
		return -1;
	memset(s, 0, sizeof(*s));
	if (c->ops->ecrr(c->ctx, XMG_CAND_REG_OWNERSHIP, &s->ownership) < 0 ||
	    c->ops->ecrr(c->ctx, XMG_CAND_REG_MODE, &s->mode) < 0 ||
	    c->ops->ecrr(c->ctx, XMG_CAND_REG_SPLIT, &s->split) < 0 ||
	    c->ops->ecrr(c->ctx, XMG_CAND_REG_CTRL, &s->ctrl) < 0 ||
	    c->ops->ecrr(c->ctx, XMG_CAND_REG_SUPPORT, &s->support) < 0)
		return -1;
	s->table_zero = true;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (c->ops->ecrr(c->ctx, (uint16_t)(XMG_CAND_TABLE_BASE + i), &s->table[i]) < 0)
			return -1;
		if (s->table[i] != 0)
			s->table_zero = false;
	}
	if (!s->table_zero)
		s->known_profile = xmg_known_profile_name(s->table);
	return 0;
}

static bool snap_baseline_ok(const struct xlp_hw_snapshot *s)
{
	return ownership_inactive_raw(s->ownership) &&
	       s->mode == XMG_CAND_MODE_DISABLED &&
	       xmg_cand_split_rest_valid(s->split) &&
	       s->ctrl == XMG_CAND_CTRL_BASELINE &&
	       s->support == XMG_CAND_SUPPORT_BASELINE;
}

static bool snap_retained_table_ok(const struct xlp_hw_snapshot *s)
{
	if (!s)
		return false;
	return s->table_zero || s->known_profile ||
	       p2d_native_curve_validate(s->table) == 0;
}

static const char *snap_retained_table_name(const struct xlp_hw_snapshot *s)
{
	if (!s)
		return "unknown_table";
	if (s->table_zero)
		return "zero_table";
	if (s->known_profile)
		return s->known_profile;
	if (p2d_native_curve_validate(s->table) == 0)
		return "custom_native_curve";
	return "unknown_table";
}

static bool snap_auto_acceptable(const struct xlp_hw_snapshot *s)
{
	return snap_baseline_ok(s) && snap_retained_table_ok(s);
}

/* Conservative observed-anomaly predicate: all hardware reads succeeded and
 * everything is exact baseline except the known split value 0x28. */
static bool snap_split_anomaly_acceptable(const struct xlp_hw_snapshot *s)
{
	/* Retained for legacy state handling only; 0x28 is now a supported
	 * foreign-bit-preserving automatic baseline accepted by snap_baseline_ok. */
	return ownership_inactive_raw(s->ownership) &&
	       s->mode == XMG_CAND_MODE_DISABLED &&
	       s->split == XLP_SPLIT_OBSERVED_ANOMALY &&
	       s->ctrl == XMG_CAND_CTRL_BASELINE &&
	       s->support == XMG_CAND_SUPPORT_BASELINE &&
	       snap_retained_table_ok(s);
}

/* New anomaly state is only eligible after a clean pre-suspend transition:
 * own custom control ended and verified, no session/lease/held reference and
 * no unreviewed fault. A held reference or unclear custom state never gets
 * released through the anomaly class. */
static bool pre_suspend_clean_transition_ok(const struct xlp *c)
{
	if (!c || !c->pm_pre_suspend_clean_idle)
		return false;
	if (c->session_active || c->lease_armed || c->module_ref_held ||
	    c->release_ref_pending || c->watchdog_claimed ||
	    c->fault_requires_review)
		return false;
	if (c->state == XLP_STATE_ACTIVE || c->state == XLP_STATE_FAULT_SAFE)
		return false;
	return true;
}

static bool snap_custom_ok(const struct xlp_hw_snapshot *s, const uint8_t *expected)
{
	if (!ownership_active_raw(s->ownership) || s->mode != XMG_CAND_MODE_CUSTOM ||
	    !xmg_cand_split_enabled_valid(s->split) || !expected)
		return false;
	return memcmp(s->table, expected, XMG_CAND_TABLE_LEN) == 0;
}

static void clear_pm_lock_state(struct xlp *c, bool clear_clean)
{
	c->power_transition_prepared = false;
	c->pm_phase = XLP_PM_PHASE_NONE;
	c->pm_pre_suspend_restore_verified = false;
	c->pm_pre_suspend_idle_release_verified = false;
	if (clear_clean)
		c->pm_pre_suspend_clean_idle = false;
}

static void hold_fault_reference(struct xlp *c);

static int sm_ecrr(void *ctx, uint16_t addr, uint8_t *out)
{
	struct xlp *c = ctx;
	int r;
	if (!c || !c->ops || !c->ops->ecrr)
		return -1;
	c->kernel_ecrr_calls++;
	r = c->ops->ecrr(c->ctx, addr, out);
	return r;
}

static int sm_ecrw(void *ctx, uint16_t addr, uint8_t value)
{
	struct xlp *c = ctx;
	int r;
	if (!c || !c->ops || !c->ops->ecrw)
		return -1;
	c->kernel_ecrw_attempts++;
	r = c->ops->ecrw(c->ctx, addr, value);
	if (r == 0) {
		c->kernel_ecrw_successes++;
		c->total_ecrw_writes++;
	}
	return r;
}

static bool sm_claim_watchdog(void *ctx)
{
	struct xlp *c = ctx;
	if (!c)
		return false;
	if ((!c->lease_armed && !c->explicit_recovery_authorized) || !c->module_ref_held)
		return false;
	c->watchdog_claimed = true;
	return true;
}

static bool sm_disarm_watchdog(void *ctx)
{
	struct xlp *c = ctx;
	if (!c)
		return false;
	c->sm_disarm_callback_seen = true;
	return true;
}

static const struct xmg_cand_hw_ops XLP_SM_OPS = {
	.ecrr = sm_ecrr,
	.ecrw = sm_ecrw,
	.claim_watchdog_for_release = sm_claim_watchdog,
	.disarm_watchdog_after_release = sm_disarm_watchdog,
};

/* Native Fan Boost path (FB1/FB2a verified): only RMW 0x0751 bit6; 0x0768
 * bit2 is read-only status; 0x0767 trigger is never written. */
/* E24 Fan Boost protocol. A port must verify the trigger, status and
 * restore behavior as well as the register addresses. */
#define XLP_BOOST_REG_CTRL	0x0751u
#define XLP_BOOST_REG_STATUS	0x0768u
#define XLP_BOOST_REG_TRIGGER	0x0767u
#define XLP_BOOST_REG_SUPPORT1	0x0765u
#define XLP_BOOST_BIT		0x40u
#define XLP_BOOST_STATUS_BIT	0x04u
#define XLP_BOOST_POLL_ATTEMPTS	20u
#define XLP_BOOST_POLL_DELAY_US	50000u
/* Bounded final post-activation fresh readback retries for transient ACPI
 * ECRR contention. Each retry still requires exact custom-active state. */
#define XLP_FINAL_READBACK_ATTEMPTS	5u
#define XLP_FINAL_READBACK_RETRY_US	20000u

static void xlp_boost_delay(struct xlp *c)
{
	if (c && c->ops && c->ops->sleep_us)
		c->ops->sleep_us(c->ctx, XLP_BOOST_POLL_DELAY_US);
}

int xlp_read_boost_status(struct xlp *c, struct xlp_boost_status *b)
{
	uint8_t ctrl = 0, status = 0, trigger = 0, support1 = 0;
	if (!c || !b || !c->ops || !c->ops->ecrr)
		return -1;
	memset(b, 0, sizeof(*b));
	if (c->ops->ecrr(c->ctx, XLP_BOOST_REG_CTRL, &ctrl) < 0 ||
	    c->ops->ecrr(c->ctx, XLP_BOOST_REG_STATUS, &status) < 0 ||
	    c->ops->ecrr(c->ctx, XLP_BOOST_REG_TRIGGER, &trigger) < 0 ||
	    c->ops->ecrr(c->ctx, XLP_BOOST_REG_SUPPORT1, &support1) < 0)
		return -1;
	b->valid = true;
	b->control_raw = ctrl;
	b->status_raw = status;
	b->trigger_raw = trigger;
	b->control_bit6 = (ctrl & XLP_BOOST_BIT) != 0;
	b->status_bit2 = (status & XLP_BOOST_STATUS_BIT) != 0;
	b->consistent = b->control_bit6 == b->status_bit2;
	b->trigger_bit2 = (trigger & XLP_BOOST_STATUS_BIT) != 0;
	/* Support byte1 bit7 is the read-only FanBoost support flag. */
	(void)support1;
	return 0;
}

static bool xlp_boost_support1_ok(struct xlp *c)
{
	uint8_t support1 = 0;
	if (!c || !c->ops || !c->ops->ecrr)
		return false;
	if (c->ops->ecrr(c->ctx, XLP_BOOST_REG_SUPPORT1, &support1) < 0)
		return false;
	return (support1 & 0x80u) != 0;
}

static int xlp_boost_clear_before_restore(struct xlp *c, const char **sm_code)
{
	uint8_t ctrl = 0, status = 0, target;
	unsigned int i;
	if (!c || !c->ops || !c->ops->ecrr || !c->ops->ecrw) {
		if (sm_code)
			*sm_code = "boost_clear_missing_ops";
		return -1;
	}
	if (sm_ecrr(c, XLP_BOOST_REG_CTRL, &ctrl) != 0 ||
	    sm_ecrr(c, XLP_BOOST_REG_STATUS, &status) != 0) {
		if (sm_code)
			*sm_code = "boost_clear_read_error";
		return -1;
	}
	if (!(ctrl & XLP_BOOST_BIT)) {
		/* No active boost bit; tolerate only a lagging status bit briefly,
		 * otherwise fail closed rather than restore with inconsistent EC. */
		for (i = 0; (status & XLP_BOOST_STATUS_BIT) && i < XLP_BOOST_POLL_ATTEMPTS; i++) {
			xlp_boost_delay(c);
			if (sm_ecrr(c, XLP_BOOST_REG_STATUS, &status) != 0) {
				if (sm_code)
					*sm_code = "boost_clear_status_read_error";
				return -1;
			}
		}
		if (status & XLP_BOOST_STATUS_BIT) {
			if (sm_code)
				*sm_code = "boost_state_inconsistent_before_restore";
			return -1;
		}
		return 0;
	}
	target = (uint8_t)(ctrl & (uint8_t)~XLP_BOOST_BIT);
	if (target != XMG_CAND_CTRL_BASELINE) {
		if (sm_code)
			*sm_code = "boost_ctrl_baseline_unexpected_before_restore";
		return -1;
	}
	if (sm_ecrw(c, XLP_BOOST_REG_CTRL, target) != 0) {
		if (sm_code)
			*sm_code = "boost_clear_write_failed";
		return -1;
	}
	for (i = 0; i < XLP_BOOST_POLL_ATTEMPTS; i++) {
		if (sm_ecrr(c, XLP_BOOST_REG_CTRL, &ctrl) == 0 &&
		    sm_ecrr(c, XLP_BOOST_REG_STATUS, &status) == 0 &&
		    !(ctrl & XLP_BOOST_BIT) && !(status & XLP_BOOST_STATUS_BIT))
			return 0;
		xlp_boost_delay(c);
	}
	if (sm_code)
		*sm_code = "boost_clear_verify_timeout";
	return -1;
}

void xlp_init(struct xlp *c, const struct xlp_ops *ops, void *ctx)
{
	if (!c)
		return;
	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->sm_ops = &XLP_SM_OPS;
	c->resume_checks_max = XLP_RESUME_CHECK_MAX;
	c->resume_budget_ms = XLP_RESUME_CHECK_BUDGET_MS;
	c->resume_interval_ms = XLP_RESUME_CHECK_INTERVAL_MS;
	c->state = XLP_STATE_LOADED_AUTOMATIC;
	c->lease_timeout_ms = XLP_LEASE_DEFAULT_MS;
	set_code(c, "loaded_automatic_no_ec_access");
}

static bool monotonic_ms(struct xlp *c, uint64_t *out)
{
	if (!c || !out || !c->ops || !c->ops->monotonic_ms)
		return false;
	*out = c->ops->monotonic_ms(c->ctx);
	return true;
}

static void release_module_ref(struct xlp *c)
{
	if (c->module_ref_held && c->ops && c->ops->module_put)
		c->ops->module_put(c->ctx);
	c->module_ref_held = false;
	c->release_ref_pending = false;
	c->watchdog_claimed = false;
}

static bool arm_lease_initial(struct xlp *c, const char *token, unsigned int lease_ms,
			      uint64_t *now_out)
{
	uint64_t now = 0;
	if (!token_valid(token) || lease_ms < XLP_LEASE_MIN_MS || lease_ms > XLP_LEASE_MAX_MS)
		return false;
	if (!c->ops || !c->ops->watchdog_arm || !c->ops->module_get || !monotonic_ms(c, &now))
		return false;
	if (c->lease_armed || c->module_ref_held || c->watchdog_claimed)
		return false;
	if (!c->ops->module_get(c->ctx))
		return false;
	c->module_ref_held = true;
	if (c->ops->watchdog_arm(c->ctx, lease_ms) != 0) {
		release_module_ref(c);
		return false;
	}
	strncpy(c->token, token, sizeof(c->token) - 1u);
	c->token[sizeof(c->token) - 1u] = '\0';
	c->lease_timeout_ms = lease_ms;
	c->lease_deadline_ms = now + (uint64_t)lease_ms;
	c->session_started_ms = now;
	c->lease_armed = true;
	c->heartbeat_seq = 0;
	*now_out = now;
	return true;
}

/* Restore an active productive session to firmware automatic while retaining
 * the exact active table.  Called under the controller mutex with an armed
 * product lease/ref.  Does not call module_put from inside the watchdog
 * callback; release is finalized by finish_cancel (command context) or
 * reconcile (after callback). */
static void reset_session_metadata(struct xlp *c)
{
	c->session_active = false;
	c->token[0] = '\0';
	c->heartbeat_seq = 0;
	c->active_profile[0] = '\0';
	c->entry_kind = XLP_ENTRY_NONE;
	c->monitor_thermal_warn_streak = 0;
	c->monitor_stall_streak = 0;
	c->monitor_pwm_zero_streak = 0;
}

static bool do_restore(struct xlp *c, const char *why, bool from_watchdog,
		       const char **code_out)
{
	const char *sm_code = "restore_precondition_failed";
	struct xlp_hw_snapshot snap;
	bool cand_ok = false;
	bool prior_fault = false;
	bool can_cand;
	int r = -1;

	if (!c || !code_out)
		return false;
	prior_fault = c->fault_requires_review;
	can_cand = c->cand_initialized && c->module_ref_held &&
		   (c->lease_armed || c->explicit_recovery_authorized);
	if (!can_cand) {
		*code_out = "restore_refused_session_or_lease_not_active";
		set_code(c, *code_out);
		return false;
	}
	if (xlp_boost_clear_before_restore(c, &sm_code) != 0) {
		r = -1;
		cand_ok = false;
	} else {
		c->cand.kernel_lock_held = true;
		r = xmg_cand_restore_retained(&c->cand, &sm_code);
		c->cand.kernel_lock_held = false;
		cand_ok = (r == 0 && strcmp(sm_code, "retained_release_verified") == 0);
	}
	if (cand_ok && xlp_read_hw_snapshot(c, &snap) == 0 && snap_baseline_ok(&snap) &&
	    memcmp(snap.table, c->cand.expected_table, XMG_CAND_TABLE_LEN) == 0) {
		bool reviewed_clear = !prior_fault || c->explicit_recovery_authorized;
		char old_active[XLP_PROFILE_MAX];
		strncpy(old_active, c->active_profile, sizeof(old_active) - 1u);
		old_active[sizeof(old_active) - 1u] = '\0';
		reset_session_metadata(c);
		if (old_active[0]) {
			strncpy(c->retained_profile, old_active, sizeof(c->retained_profile) - 1u);
			c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
		}
		c->hardware_auto_verified = true;
		c->lease_deadline_ms = 0;
		c->last_restore_ms = c->ops && c->ops->monotonic_ms ? c->ops->monotonic_ms(c->ctx) : 0;
		c->restore_successes++;
		c->fault_requires_review = !reviewed_clear;
		if (reviewed_clear) {
			c->fault_reason[0] = '\0';
			c->state = XLP_STATE_RESTORED_AUTOMATIC;
			c->release_ref_pending = from_watchdog;
			c->release_ref_after_cancel = !from_watchdog;
			c->post_cancel_required = !from_watchdog;
			if (from_watchdog)
				c->lease_armed = false;
			if (from_watchdog)
				snprintf(c->last_code, sizeof(c->last_code),
					 "lease_expired_restored_automatic_pending_ref_release:%s", why);
			else
				snprintf(c->last_code, sizeof(c->last_code),
					 "restored_automatic_retained_verified:%s", why);
		} else {
			/* Hardware restored automatically, but an earlier unreviewed
			 * fault stays flagged until explicit fault_release. */
			c->state = XLP_STATE_FAULT_SAFE;
			c->hardware_auto_verified = true;
			c->release_ref_pending = false;
			c->release_ref_after_cancel = false;
			c->post_cancel_required = !from_watchdog;
			if (from_watchdog)
				c->lease_armed = false;
			snprintf(c->last_code, sizeof(c->last_code),
				 "fault_review_required_restore_completed:%s", why);
		}
		c->explicit_recovery_authorized = false;
		set_code(c, c->last_code);
		*code_out = c->last_code;
		return true;
	}
	/* Failure: distinguish a verified safe automatic fallback from an
	 * unresolved fault state. Never release ref blindly. */
	reset_session_metadata(c);
	c->state = XLP_STATE_FAULT_SAFE;
	c->restore_failures++;
	c->fault_requires_review = true;
	c->hardware_auto_verified = false;
	snprintf(c->fault_reason, sizeof(c->fault_reason), "restore_failed:%s",
		 sm_code ? sm_code : "unknown");
	c->release_ref_pending = false;
	c->lease_deadline_ms = 0;
	if (from_watchdog) {
		c->lease_armed = false;
	} else {
		c->post_cancel_required = true;
		c->release_ref_after_cancel = false;
	}
	c->explicit_recovery_authorized = false;
	c->last_restore_ms = c->ops && c->ops->monotonic_ms ? c->ops->monotonic_ms(c->ctx) : 0;
	snprintf(c->last_code, sizeof(c->last_code), "fault_safe_restore_failed_ref_retained:%s",
		 sm_code ? sm_code : "unknown");
	set_code(c, c->last_code);
	*code_out = c->last_code;
	return false;
}

static bool validate_fresh_custom(struct xlp *c, const char **reason)
{
	struct xlp_hw_snapshot snap;
	if (!c->cand_initialized || !c->ops || !c->ops->ecrr) {
		*reason = "control_state_not_initialized";
		return false;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		*reason = "control_state_read_error";
		return false;
	}
	if (!snap_custom_ok(&snap, c->cand.expected_table)) {
		if (!ownership_active_raw(snap.ownership))
			*reason = "control_state_ownership_not_active";
		else if (snap.mode != XMG_CAND_MODE_CUSTOM)
			*reason = "control_state_mode_not_custom";
		else if (!xmg_cand_split_enabled_valid(snap.split))
			*reason = "control_state_split_not_enabled";
		else
			*reason = "control_state_table_or_value_mismatch";
		return false;
	}
	*reason = NULL;
	return true;
}

#define XLP_EC_THERMAL_HARD_RAW 95u
#define XLP_EC_THERMAL_WARN_RAW 85u
#define XLP_GPU_THERMAL_WARN_RAW 85u
#define XLP_STALL_RPM_FLOOR 300u
#define XLP_HAZARD_CONFIRM_RENEWALS 3u
#define XLP_THERMAL_HOLD_HAZARD "sustained_thermal_anomaly"

static bool precheck_entry_telemetry(struct xlp *c, const char **code_out)
{
	uint8_t et = 0, gc = 0, p1 = 0, p2 = 0, h = 0, l = 0, sh = 0, sl = 0;
	unsigned int ec;
	(void)p1; (void)p2; (void)h; (void)l; (void)sh; (void)sl;

	if (!c->ops || !c->ops->ecrr ||
	    c->ops->ecrr(c->ctx, 0x043eu, &et) < 0 ||
	    c->ops->ecrr(c->ctx, 0x044fu, &gc) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075bu, &p1) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075cu, &p2) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0464u, &h) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0465u, &l) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046cu, &sh) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046du, &sl) < 0) {
		*code_out = "activate_refused_pre_entry_telemetry_read_error_no_writes";
		return false;
	}
	ec = (unsigned int)(et & 0x7fu);
	if (ec == 0 || gc == 0 || gc > 120) {
		*code_out = "activate_refused_pre_entry_invalid_telemetry_no_writes";
		return false;
	}
	if (ec > XLP_EC_THERMAL_HARD_RAW) {
		*code_out = "activate_refused_pre_entry_ec_temp_above_hard_limit_95c_no_writes";
		return false;
	}
	/* In firmware automatic PWM0/RPM0 can be a legitimate idle/stopped fan or
	 * initial spin-up; do not classify it as active-custom command stall. */
	return true;
}

static bool final_activation_hard_check(struct xlp *c, const char **hazard_reason)
{
	uint8_t et = 0, gc = 0, p1 = 0, p2 = 0, h = 0, l = 0, sh = 0, sl = 0;
	unsigned int ec;
	(void)p1; (void)p2; (void)h; (void)l; (void)sh; (void)sl;

	if (!c->ops || !c->ops->ecrr ||
	    c->ops->ecrr(c->ctx, 0x043eu, &et) < 0 ||
	    c->ops->ecrr(c->ctx, 0x044fu, &gc) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075bu, &p1) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075cu, &p2) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0464u, &h) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0465u, &l) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046cu, &sh) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046du, &sl) < 0) {
		*hazard_reason = "invalid_telemetry_final_activation_read_error";
		return false;
	}
	ec = (unsigned int)(et & 0x7fu);
	if (ec == 0 || gc == 0 || gc > 120) {
		*hazard_reason = "invalid_telemetry_final_activation_implausible";
		return false;
	}
	if (ec > XLP_EC_THERMAL_HARD_RAW) {
		*hazard_reason = "thermal_ec_temp_above_hard_limit_95c_final_activation";
		return false;
	}
	/* Evaluate only hard thermal limit during final activation validation.
	 * Low PWM/RPM here is allowed for initial fan spin-up; transient warning
	 * streak is initialized but not failed; stall streak resets to zero. */
	c->monitor_stall_streak = 0;
	c->monitor_pwm_zero_streak = 0;
	if (ec >= XLP_EC_THERMAL_WARN_RAW || gc >= XLP_GPU_THERMAL_WARN_RAW)
		c->monitor_thermal_warn_streak = 1;
	else
		c->monitor_thermal_warn_streak = 0;
	return true;
}

static int cmd_boost_set(struct xlp *c, bool on, const char *arg,
			const char **code_out)
{
	struct xlp_hw_snapshot snap;
	struct xlp_boost_status bs;
	uint8_t ctrl = 0, status = 0, original_ctrl = 0, target;
	bool overlay = false, idle = false;
	unsigned int i;
	const char *fail_code = NULL;

	if (!c || !code_out || (arg && *arg))
		return -1;
	if (c->resume_pending) {
		*code_out = "boost_refused_resume_pending_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->power_transition_prepared) {
		*code_out = "boost_refused_power_transition_prepared_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED) {
		*code_out = "boost_refused_split_anomaly_blocked_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review) {
		*code_out = "boost_refused_fault_state_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_ACTIVE && c->session_active && c->lease_armed &&
	    c->module_ref_held && c->cand_initialized) {
		overlay = true;
	} else if ((c->state == XLP_STATE_LOADED_AUTOMATIC ||
		    c->state == XLP_STATE_RESTORED_AUTOMATIC) &&
		   !c->session_active && !c->lease_armed && !c->module_ref_held &&
		   !c->release_ref_pending && !c->watchdog_claimed) {
		idle = true;
	} else {
		*code_out = "boost_refused_state_not_idle_automatic_or_active_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (!xlp_boost_support1_ok(c)) {
		*code_out = "boost_refused_support_bit_not_set_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_boost_status(c, &bs) != 0 || !bs.valid) {
		*code_out = "boost_refused_status_read_error_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (bs.trigger_bit2) {
		*code_out = "boost_refused_trigger_bit_set_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (!bs.consistent) {
		*code_out = "boost_refused_control_status_inconsistent_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (bs.control_bit6 == on) {
		*code_out = on ? "boost_already_active_no_writes" : "boost_already_inactive_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (idle && on && !c->hardware_auto_verified) {
		/* Require explicit fresh automatic verification before idle boost-on;
		 * boost-off is allowed as recovery even if verification was lost. */
		*code_out = "boost_refused_automatic_not_verified_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		*code_out = "boost_refused_hardware_read_error_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (overlay) {
		if (!snap_custom_ok(&snap, c->cand.expected_table) ||
		    snap.support != XMG_CAND_SUPPORT_BASELINE) {
			*code_out = "boost_refused_active_custom_state_not_verified_no_writes";
			set_code(c, *code_out);
			return 0;
		}
	} else {
		if (snap.support != XMG_CAND_SUPPORT_BASELINE ||
		    snap.mode != XMG_CAND_MODE_DISABLED ||
		    !ownership_inactive_raw(snap.ownership) ||
		    !xmg_cand_split_rest_valid(snap.split) ||
		    !snap_retained_table_ok(&snap)) {
			*code_out = "boost_refused_automatic_baseline_not_verified_no_writes";
			set_code(c, *code_out);
			return 0;
		}
	}
	if (snap.ctrl != (on ? XMG_CAND_CTRL_BASELINE :
			   (uint8_t)(XMG_CAND_CTRL_BASELINE | XLP_BOOST_BIT))) {
		*code_out = "boost_refused_ctrl_baseline_mismatch_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	original_ctrl = snap.ctrl;
	target = on ? (uint8_t)(snap.ctrl | XLP_BOOST_BIT) :
		     (uint8_t)(snap.ctrl & (uint8_t)~XLP_BOOST_BIT);
	if (sm_ecrw(c, XLP_BOOST_REG_CTRL, target) != 0) {
		fail_code = "boost_write_failed";
	} else {
		for (i = 0; i < XLP_BOOST_POLL_ATTEMPTS; i++) {
			if (sm_ecrr(c, XLP_BOOST_REG_CTRL, &ctrl) == 0 &&
			    sm_ecrr(c, XLP_BOOST_REG_STATUS, &status) == 0 &&
			    (((ctrl & XLP_BOOST_BIT) != 0) == on) &&
			    (((status & XLP_BOOST_STATUS_BIT) != 0) == on)) {
				if (idle)
					c->hardware_auto_verified = !on;
				*code_out = on ? "boost_on_verified" : "boost_off_verified";
				set_code(c, *code_out);
				return 0;
			}
			xlp_boost_delay(c);
		}
		fail_code = on ? "boost_on_verify_timeout" : "boost_off_verify_timeout";
	}
	/* Roll back to the original stable control/status state once; never loop. */
	if (sm_ecrr(c, XLP_BOOST_REG_CTRL, &ctrl) == 0 &&
	    ctrl != original_ctrl) {
		(void)sm_ecrw(c, XLP_BOOST_REG_CTRL, original_ctrl);
		for (i = 0; i < XLP_BOOST_POLL_ATTEMPTS; i++) {
			if (sm_ecrr(c, XLP_BOOST_REG_CTRL, &ctrl) == 0 &&
			    sm_ecrr(c, XLP_BOOST_REG_STATUS, &status) == 0 &&
			    ctrl == original_ctrl &&
			    (((status & XLP_BOOST_STATUS_BIT) != 0) == !on)) {
				*code_out = on ? "boost_on_failed_rolled_back_inactive" :
						"boost_off_failed_rolled_back_active";
				set_code(c, *code_out);
				return 0;
			}
			xlp_boost_delay(c);
		}
	}
	*code_out = fail_code ? fail_code : "boost_write_failed";
	set_code(c, *code_out);
	return 0;
}

static int cmd_verify_automatic(struct xlp *c, const char *arg, const char **code_out)
{
	struct xlp_hw_snapshot snap;
	if (arg && *arg)
		return -1;
	if (c->resume_pending) {
		c->hardware_auto_verified = false;
		*code_out = "verify_automatic_refused_resume_pending_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->power_transition_prepared) {
		c->hardware_auto_verified = false;
		*code_out = "verify_automatic_refused_power_transition_prepared_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED) {
		c->hardware_auto_verified = false;
		*code_out = "verify_automatic_refused_split_anomaly_activation_blocked_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->session_active || c->lease_armed || c->module_ref_held ||
	    c->state == XLP_STATE_ACTIVE || c->state == XLP_STATE_FAULT_SAFE) {
		c->hardware_auto_verified = false;
		*code_out = "verify_automatic_refused_session_fault_or_active_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		c->hardware_auto_verified = false;
		c->retained_profile[0] = '\0';
		*code_out = "verify_automatic_failed_ec_read_error_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (ownership_inactive_raw(snap.ownership) &&
	    snap.mode == XMG_CAND_MODE_DISABLED &&
	    xmg_cand_split_rest_valid(snap.split) &&
	    snap.ctrl == XMG_CAND_CTRL_BASELINE &&
	    snap.support == XMG_CAND_SUPPORT_BASELINE) {
		if (snap.table_zero) {
			c->hardware_auto_verified = true;
			strncpy(c->retained_profile, "zero_table", sizeof(c->retained_profile) - 1u);
			c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
			*code_out = "automatic_verified_zero_table_readonly";
			set_code(c, *code_out);
			return 0;
		}
		if (snap.known_profile) {
			c->hardware_auto_verified = true;
			strncpy(c->retained_profile, snap.known_profile, sizeof(c->retained_profile) - 1u);
			c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
			*code_out = "automatic_verified_known_retained_table_readonly";
			set_code(c, *code_out);
			return 0;
		}
		if (p2d_native_curve_validate(snap.table) == 0) {
			c->hardware_auto_verified = true;
			strncpy(c->retained_profile, "custom_native_curve", sizeof(c->retained_profile) - 1u);
			c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
			*code_out = "automatic_verified_native_curve_retained_table_readonly";
			set_code(c, *code_out);
			return 0;
		}
		c->hardware_auto_verified = false;
		strncpy(c->retained_profile, "unknown_table", sizeof(c->retained_profile) - 1u);
		c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
		*code_out = "verify_automatic_refused_unknown_table_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	c->hardware_auto_verified = false;
	strncpy(c->retained_profile, "unexpected_state", sizeof(c->retained_profile) - 1u);
	c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
	if (ownership_active_raw(snap.ownership))
		*code_out = "verify_automatic_refused_ownership_active_no_writes";
	else
		*code_out = "verify_automatic_refused_baseline_mismatch_no_writes";
	set_code(c, *code_out);
	return 0;
}

static bool handle_runtime_hazard(struct xlp *c, const char *reason, const char **code_out)
{
	c->monitor_hazard_events++;
	snprintf(c->last_hazard, sizeof(c->last_hazard), "%s", reason);
	/* Only a pure sustained temperature warning can use normal restore.
	 * do_restore still requires full readback before releasing ownership. */
	if (strcmp(reason, XLP_THERMAL_HOLD_HAZARD) != 0) {
		c->fault_requires_review = true;
		snprintf(c->fault_reason, sizeof(c->fault_reason), "runtime_hazard:%s", reason);
	}
	(void)do_restore(c, reason, false, code_out);
	return true;
}

static bool monitor_active_telemetry(struct xlp *c, const char **hazard_reason)
{
	uint8_t et = 0, gc = 0, p1 = 0, p2 = 0, h = 0, l = 0, sh = 0, sl = 0;
	unsigned int rpm1, rpm2, ec;
	bool warn, stall;

	if (!c->ops || !c->ops->ecrr ||
	    c->ops->ecrr(c->ctx, 0x043eu, &et) < 0 ||
	    c->ops->ecrr(c->ctx, 0x044fu, &gc) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075bu, &p1) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075cu, &p2) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0464u, &h) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0465u, &l) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046cu, &sh) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046du, &sl) < 0) {
		*hazard_reason = "invalid_telemetry_ec_read_error";
		return false;
	}
	ec = (unsigned int)(et & 0x7fu);
	if (ec == 0 || gc == 0 || gc > 120) {
		*hazard_reason = "invalid_telemetry_implausible_temperature";
		return false;
	}
	if (ec > XLP_EC_THERMAL_HARD_RAW) {
		*hazard_reason = "thermal_ec_temp_above_hard_limit_95c";
		return false;
	}
	if (p1 == 0 || p2 == 0) {
		if (c->monitor_pwm_zero_streak < 1000u)
			c->monitor_pwm_zero_streak++;
	} else {
		c->monitor_pwm_zero_streak = 0;
	}
	if (c->monitor_pwm_zero_streak >= XLP_HAZARD_CONFIRM_RENEWALS) {
		*hazard_reason = "confirmed_pwm_zero_during_custom_active";
		return false;
	}
	rpm1 = ((unsigned int)h << 8) | l;
	rpm2 = ((unsigned int)sh << 8) | sl;
	stall = (p1 > 0 && p2 > 0) &&
		((rpm1 < XLP_STALL_RPM_FLOOR) || (rpm2 < XLP_STALL_RPM_FLOOR));
	if (stall) {
		if (c->monitor_stall_streak < 1000u)
			c->monitor_stall_streak++;
	} else if (p1 > 0 && p2 > 0) {
		c->monitor_stall_streak = 0;
	} else {
		c->monitor_stall_streak = 0;
	}
	warn = (ec >= XLP_EC_THERMAL_WARN_RAW) || (gc >= XLP_GPU_THERMAL_WARN_RAW);
	if (warn) {
		if (c->monitor_thermal_warn_streak < 1000u)
			c->monitor_thermal_warn_streak++;
	} else {
		c->monitor_thermal_warn_streak = 0;
	}
	if (c->monitor_stall_streak >= XLP_HAZARD_CONFIRM_RENEWALS) {
		*hazard_reason = "confirmed_commanded_fan_stall";
		return false;
	}
	if (c->monitor_thermal_warn_streak >= XLP_HAZARD_CONFIRM_RENEWALS) {
		*hazard_reason = (!p1 || !p2 || p1 > 200u || p2 > 200u || stall) ?
			"thermal_anomaly_with_fan_telemetry_warning" : XLP_THERMAL_HOLD_HAZARD;
		return false;
	}
	return true;
}

static int cmd_activate(struct xlp *c, const char *arg, const char **code_out)
{
	char profile[XLP_PROFILE_MAX], tok[65], hex[193], tok_lease[32];
	unsigned int lease_ms = 0;
	uint64_t lease_v = 0, now = 0;
	uint8_t table[XMG_CAND_TABLE_LEN];
	struct xlp_hw_snapshot snap;
	const char *pname;
	const char *sm_code = "activate_precondition_failed";
	int n = 0, r = -1;
	bool use_fast = false, use_transition = false, use_zero = false;
	uint8_t prev_table[XMG_CAND_TABLE_LEN];

	if (!arg || sscanf(arg, "%63s %31s %64s %192s %n", profile, tok_lease, tok, hex, &n) != 4 ||
	    arg[n] != '\0')
		return -1;
	if (!parse_u64_dec(tok_lease, &lease_v) || lease_v < XLP_LEASE_MIN_MS || lease_v > XLP_LEASE_MAX_MS)
		return -1;
	lease_ms = (unsigned int)lease_v;
	if (!token_valid(tok) || !parse_table_hex(hex, table))
		return -1;
	pname = xmg_known_profile_name(table);
	if (pname) {
		if (strcmp(pname, profile) != 0)
			return -1;
	} else if (strncmp(profile, "custom_lcc_", 11) != 0) {
		return -1;
	}
	if (c->resume_pending) {
		*code_out = "activate_refused_resume_pending_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->power_transition_prepared) {
		*code_out = "activate_refused_power_transition_prepared_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED) {
		*code_out = "activate_refused_split_anomaly_activation_blocked_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review ||
	    c->session_active || c->lease_armed || c->module_ref_held ||
	    c->release_ref_pending || c->watchdog_claimed) {
		*code_out = "activate_refused_existing_session_fault_or_ref";
		set_code(c, *code_out);
		return 0;
	}
	if (!precheck_entry_telemetry(c, code_out)) {
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		*code_out = "activate_refused_hardware_read_error_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (!snap_baseline_ok(&snap)) {
		*code_out = "activate_refused_not_verified_automatic_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (!snap_retained_table_ok(&snap)) {
		*code_out = "activate_refused_unknown_retained_table_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	if (!snap.table_zero && memcmp(snap.table, table, XMG_CAND_TABLE_LEN) == 0) {
		use_fast = true;
	} else if (!snap.table_zero) {
		use_transition = true;
		memcpy(prev_table, snap.table, XMG_CAND_TABLE_LEN);
	} else {
		use_zero = true;
	}
	if (!arm_lease_initial(c, tok, lease_ms, &now)) {
		*code_out = "activate_refused_lease_or_watchdog_or_ref_arm_failed_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	strncpy(c->active_profile, profile, sizeof(c->active_profile) - 1u);
	c->active_profile[sizeof(c->active_profile) - 1u] = '\0';
	c->retained_profile[0] = '\0';
	memset(&c->cand, 0, sizeof(c->cand));
	c->cand.kernel_lock_held = true;
	if (use_fast) {
		r = xmg_cand_fast_reentry_retained(&c->cand, c->sm_ops, c,
						   table, &sm_code);
		c->entry_kind = XLP_ENTRY_FAST_REENTRY_3W;
	} else if (use_transition) {
		r = xmg_cand_enter_custom_active_from_retained(&c->cand, c->sm_ops, c,
							       prev_table, table, &sm_code);
		c->entry_kind = XLP_ENTRY_PROFILE_TRANSITION_99W;
	} else if (use_zero) {
		r = xmg_cand_enter_custom_active(&c->cand, c->sm_ops, c, table, &sm_code);
		c->entry_kind = XLP_ENTRY_ZERO_TABLE_ENTRY_99W;
	}
	c->cand.kernel_lock_held = false;
	c->cand_initialized = (r == 0);
	if (r == 0 && c->cand.lifecycle == XMG_LC_CUSTOM_ACTIVE &&
	    c->cand.ownership == XMG_OWN_HELD && c->cand.table_state == XMG_TABLE_CONFIGURED &&
	    c->lease_armed && c->module_ref_held && c->heartbeat_seq == 0) {
		struct xlp_hw_snapshot check;
		bool final_readback_ok = false;
		unsigned int final_readback_attempt;
		/* The ACPI ECRR path can transiently contend with firmware/other EC
		 * users right after the activation burst (observed on first cold-boot
		 * entry). Re-read the complete untouched state a few times before
		 * treating the activation as unverified; every successful read must
		 * still match exactly and the lease keeps running during retries. */
		for (final_readback_attempt = 0;
		     final_readback_attempt < XLP_FINAL_READBACK_ATTEMPTS;
		     final_readback_attempt++) {
			if (xlp_read_hw_snapshot(c, &check) == 0 &&
			    snap_custom_ok(&check, table)) {
				final_readback_ok = true;
				break;
			}
			if (final_readback_attempt + 1u < XLP_FINAL_READBACK_ATTEMPTS &&
			    c->ops && c->ops->sleep_us)
				c->ops->sleep_us(c->ctx, XLP_FINAL_READBACK_RETRY_US);
		}
		if (final_readback_ok) {
			uint64_t now_confirm = 0;
			if (monotonic_ms(c, &now_confirm) &&
			    now_confirm < c->lease_deadline_ms) {
				const char *final_hazard = NULL;
				if (!final_activation_hard_check(c, &final_hazard)) {
					c->cand_initialized = true;
					(void)handle_runtime_hazard(c, final_hazard ? final_hazard : "final_activation_hazard", code_out);
					return 0;
				}
				c->state = XLP_STATE_ACTIVE;
				c->session_active = true;
				c->hardware_auto_verified = false;
				c->fault_requires_review = false;
				c->fault_reason[0] = '\0';
				c->last_code[0] = '\0';
				snprintf(c->last_code, sizeof(c->last_code),
					 "active_custom_verified:%s:%s", xlp_entry_kind_name(c->entry_kind),
					 sm_code ? sm_code : "ok");
				set_code(c, c->last_code);
				*code_out = c->last_code;
				return 0;
			}
			sm_code = monotonic_ms(c, &now_confirm) ?
				"activation_lease_expired_before_confirmation" :
				"activation_lease_clock_unverifiable_before_confirmation";
			c->cand_initialized = true;
			(void)do_restore(c, sm_code, false, code_out);
			return 0;
		}
		sm_code = "activate_final_fresh_readback_failed";
	}
	/* Activation failed. Verify safe automatic rollback if possible; only
	 * then request outside-mutex watchdog cancel and module-ref release. */
	c->session_active = false;
	if (xlp_read_hw_snapshot(c, &snap) == 0 && snap_baseline_ok(&snap) &&
	    snap_retained_table_ok(&snap)) {
		c->state = XLP_STATE_RESTORED_AUTOMATIC;
		c->hardware_auto_verified = true;
		c->fault_requires_review = false;
		c->fault_reason[0] = '\0';
		strncpy(c->retained_profile, snap_retained_table_name(&snap),
			sizeof(c->retained_profile) - 1u);
		c->post_cancel_required = true;
		c->release_ref_after_cancel = true;
		c->lease_deadline_ms = 0;
		c->active_profile[0] = '\0';
		c->token[0] = '\0';
		c->heartbeat_seq = 0;
		c->entry_kind = XLP_ENTRY_NONE;
		snprintf(c->last_code, sizeof(c->last_code),
			 "activate_failed_rolled_back_automatic_verified:%s",
			 sm_code ? sm_code : "unknown");
		set_code(c, c->last_code);
		*code_out = c->last_code;
		return 0;
	}
	/* Ambiguous/unsafe partial state: retain reference, leave the watchdog
	 * armed so the independent kernel lease expiry still attempts recovery. */
	c->state = XLP_STATE_FAULT_SAFE;
	c->fault_requires_review = true;
	c->hardware_auto_verified = false;
	snprintf(c->fault_reason, sizeof(c->fault_reason), "activation_failed:%s",
		 sm_code ? sm_code : "unknown");
	snprintf(c->last_code, sizeof(c->last_code),
		 "fault_safe_activation_failed_ref_retained:%s", sm_code ? sm_code : "unknown");
	set_code(c, c->last_code);
	*code_out = c->last_code;
	return 0;
}

static int cmd_renew(struct xlp *c, const char *arg, const char **code_out)
{
	char tok[65], tok_seq[64];
	uint64_t seq = 0, now = 0, now2 = 0;
	const char *reason = NULL;
	int n = 0;

	if (!arg || sscanf(arg, "%64s %63s %n", tok, tok_seq, &n) != 2 ||
	    arg[n] != '\0')
		return -1;
	if (!parse_u64_dec(tok_seq, &seq))
		return -1;
	if (!token_valid(tok))
		return -1;
	if (!c->session_active || c->state != XLP_STATE_ACTIVE || !c->lease_armed ||
	    !c->module_ref_held || c->watchdog_claimed) {
		c->heartbeat_rejects++;
		*code_out = "renew_refused_session_not_active";
		set_code(c, *code_out);
		return 0;
	}
	if (strcmp(tok, c->token) != 0) {
		c->heartbeat_rejects++;
		*code_out = "renew_refused_token_mismatch";
		set_code(c, *code_out);
		return 0;
	}
	if (!monotonic_ms(c, &now)) {
		c->heartbeat_rejects++;
		*code_out = "renew_refused_monotonic_clock_unavailable";
		set_code(c, *code_out);
		return 0;
	}
	if (seq <= c->heartbeat_seq) {
		c->heartbeat_rejects++;
		*code_out = "renew_refused_heartbeat_sequence_not_advanced";
		set_code(c, *code_out);
		return 0;
	}
	if (now >= c->lease_deadline_ms) {
		c->heartbeat_rejects++;
		(void)do_restore(c, "lease_expired_before_renew", false, code_out);
		return 0;
	}
	if (!validate_fresh_custom(c, &reason)) {
		c->heartbeat_rejects++;
		do_restore(c, reason ? reason : "hardware_state_invalid", false, code_out);
		return 0;
	}
	{
		const char *hazard = NULL;
		if (!monitor_active_telemetry(c, &hazard)) {
			c->heartbeat_rejects++;
			(void)handle_runtime_hazard(c, hazard ? hazard : "runtime_monitor_hazard", code_out);
			return 0;
		}
	}
	if (!monotonic_ms(c, &now2) || now2 >= c->lease_deadline_ms) {
		c->heartbeat_rejects++;
		(void)do_restore(c, "lease_expired_during_renew_validation", false, code_out);
		return 0;
	}
	if (!c->ops || !c->ops->watchdog_arm ||
	    c->ops->watchdog_arm(c->ctx, c->lease_timeout_ms) != 0) {
		c->heartbeat_rejects++;
		(void)do_restore(c, "watchdog_arm_failed_on_renew", false, code_out);
		return 0;
	}
	c->lease_deadline_ms = now2 + (uint64_t)c->lease_timeout_ms;
	c->heartbeat_seq = seq;
	c->heartbeat_accepts++;
	*code_out = "heartbeat_renewed_productive";
	set_code(c, *code_out);
	return 0;
}

static int cmd_restore(struct xlp *c, const char *arg, const char **code_out)
{
	if (arg && *arg && !token_valid(arg))
		return -1;
	if (c->state == XLP_STATE_FAULT_SAFE) {
		*code_out = "restore_refused_fault_safe_requires_explicit_recovery";
		set_code(c, *code_out);
		return 0;
	}
	if (!c->session_active || c->state != XLP_STATE_ACTIVE) {
		*code_out = "restore_refused_no_active_session";
		set_code(c, *code_out);
		return 0;
	}
	(void)do_restore(c, "service_restore", false, code_out);
	return 0;
}

static int cmd_reconcile(struct xlp *c, const char *arg, const char **code_out)
{
	struct xlp_hw_snapshot snap;
	if (arg && *arg)
		return -1;
	if (!c->module_ref_held) {
		*code_out = "reconcile_no_module_ref_held";
		set_code(c, *code_out);
		return 0;
	}
	if (c->fault_requires_review || c->state != XLP_STATE_RESTORED_AUTOMATIC ||
	    !c->hardware_auto_verified || c->session_active || c->lease_armed) {
		*code_out = "reconcile_refused_state_requires_review";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0 || !snap_baseline_ok(&snap) ||
	    !snap_retained_table_ok(&snap)) {
		*code_out = "reconcile_refused_fresh_automatic_state_not_verified";
		set_code(c, *code_out);
		return 0;
	}
	release_module_ref(c);
	*code_out = "reconcile_module_ref_released_verified_automatic";
	set_code(c, *code_out);
	return 0;
}

static int cmd_fault_release(struct xlp *c, const char *arg, const char **code_out)
{
	struct xlp_hw_snapshot snap;
	if (arg && *arg)
		return -1;
	if (!c->module_ref_held || c->state != XLP_STATE_FAULT_SAFE || c->session_active ||
	    c->lease_armed) {
		*code_out = "fault_release_refused_not_idle_fault_with_ref";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0 || !snap_baseline_ok(&snap) ||
	    !snap_retained_table_ok(&snap)) {
		*code_out = "fault_release_refused_fresh_automatic_state_not_verified";
		set_code(c, *code_out);
		return 0;
	}
	release_module_ref(c);
	reset_session_metadata(c);
	c->fault_requires_review = false;
	c->fault_reason[0] = '\0';
	c->hardware_auto_verified = true;
	c->lease_deadline_ms = 0;
	clear_pm_lock_state(c, true);
	c->state = XLP_STATE_RESTORED_AUTOMATIC;
	strncpy(c->retained_profile, snap_retained_table_name(&snap),
		sizeof(c->retained_profile) - 1u);
	*code_out = "fault_release_verified_automatic_ref_released";
	set_code(c, *code_out);
	return 0;
}

static bool reviewed_cleanup_ownership_held(struct xlp *c, const char **code_out)
{
	struct xlp_hw_snapshot snap, chk;
	uint8_t b = 0, target;
	unsigned int i;
	const char *preserved_name = NULL;
	const char *fail_code = "fault_recovery_reviewed_cleanup_failed_ref_retained";

	if (!c->explicit_recovery_authorized || !c->module_ref_held ||
	    !c->ops || !c->ops->ecrr || !c->ops->ecrw) {
		*code_out = "reviewed_cleanup_refused_not_explicit_or_missing_ref";
		set_code(c, *code_out);
		return false;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0 || !ownership_active_raw(snap.ownership) ||
	    snap.ctrl != XMG_CAND_CTRL_BASELINE || snap.support != XMG_CAND_SUPPORT_BASELINE) {
		*code_out = "reviewed_cleanup_refused_state_not_ownership_held_baseline";
		set_code(c, *code_out);
		return false;
	}
	/* Ensure custom disabled + split restored with fresh readback. */
	if (snap.mode != XMG_CAND_MODE_DISABLED) {
		if (sm_ecrw(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_DISABLED) != 0 ||
		    sm_ecrr(c, XMG_CAND_REG_MODE, &b) != 0 || b != XMG_CAND_MODE_DISABLED)
			goto fail;
	}
	if (!xmg_cand_split_rest_valid(snap.split)) {
		/* Bit-selective restore: clear bit7 only, preserve foreign bits. */
		if (!xmg_cand_split_enabled_valid(snap.split) ||
		    sm_ecrw(c, XMG_CAND_REG_SPLIT, xmg_cand_split_disable_rmw(snap.split)) != 0 ||
		    sm_ecrr(c, XMG_CAND_REG_SPLIT, &b) != 0 ||
		    b != xmg_cand_split_disable_rmw(snap.split))
			goto fail;
	}
	if (xlp_read_hw_snapshot(c, &chk) != 0 || !ownership_active_raw(chk.ownership) ||
	    chk.mode != XMG_CAND_MODE_DISABLED || !xmg_cand_split_rest_valid(chk.split))
		goto fail;
	if (xmg_known_profile_name(chk.table))
		preserved_name = xmg_known_profile_name(chk.table);
	if (!preserved_name) {
		/* Known profile cannot be preserved: zero entire table in verified
		 * table order before any ownership release. */
		for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
			uint8_t off = p2c_fan_table_write_offset(i);
			if (sm_ecrw(c, (uint16_t)(XMG_CAND_TABLE_BASE + off), 0u) != 0)
				goto fail;
		}
		for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
			if (sm_ecrr(c, (uint16_t)(XMG_CAND_TABLE_BASE + i), &b) != 0 || b != 0)
				goto fail;
		}
	}
	/* Fresh full readback before explicit ownership release; only active
	 * ownership verified by this operation is released, preserving other bits. */
	if (xlp_read_hw_snapshot(c, &chk) != 0 || !ownership_active_raw(chk.ownership) ||
	    chk.mode != XMG_CAND_MODE_DISABLED || !xmg_cand_split_rest_valid(chk.split))
		goto fail;
	if (preserved_name) {
		if (xmg_known_profile_name(chk.table) != preserved_name)
			goto fail;
	} else if (!chk.table_zero) {
		goto fail;
	}
	target = (uint8_t)(chk.ownership & (uint8_t)~XMG_CAND_OWN_BIT);
	if (sm_ecrw(c, XMG_CAND_REG_OWNERSHIP, target) != 0 ||
	    sm_ecrr(c, XMG_CAND_REG_OWNERSHIP, &b) != 0 ||
	    !ownership_inactive_raw(b))
		goto fail;
	if (xlp_read_hw_snapshot(c, &chk) != 0 || !snap_baseline_ok(&chk) ||
	    (!chk.table_zero && !xmg_known_profile_name(chk.table)))
		goto fail;
	reset_session_metadata(c);
	c->state = XLP_STATE_RESTORED_AUTOMATIC;
	c->hardware_auto_verified = true;
	c->fault_requires_review = false;
	c->fault_reason[0] = '\0';
	c->lease_deadline_ms = 0;
	c->lease_armed = false;
	c->release_ref_pending = false;
	c->release_ref_after_cancel = true;
	c->post_cancel_required = true;
	clear_pm_lock_state(c, true);
	c->explicit_recovery_authorized = false;
	c->restore_successes++;
	if (preserved_name)
		strncpy(c->retained_profile, preserved_name, sizeof(c->retained_profile) - 1u);
	else
		strncpy(c->retained_profile, "zero_table", sizeof(c->retained_profile) - 1u);
	c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
	c->last_restore_ms = c->ops && c->ops->monotonic_ms ? c->ops->monotonic_ms(c->ctx) : 0;
	*code_out = "fault_recovery_reviewed_cleanup_released_automatic";
	set_code(c, *code_out);
	return true;

fail:
	c->state = XLP_STATE_FAULT_SAFE;
	c->fault_requires_review = true;
	c->hardware_auto_verified = false;
	if (!c->fault_reason[0])
		snprintf(c->fault_reason, sizeof(c->fault_reason), "reviewed_cleanup_failed");
	c->explicit_recovery_authorized = false;
	*code_out = fail_code;
	set_code(c, *code_out);
	return 0;
}

static int cmd_fault_recovery(struct xlp *c, const char *arg, const char **code_out)
{
	struct xlp_hw_snapshot snap, cs;
	uint8_t expected[XMG_CAND_TABLE_LEN];
	unsigned int i;
	bool have_expected = false;
	bool ret = false;

	if (!arg || strcmp(arg, "confirm") != 0)
		return -1;
	if (c->state != XLP_STATE_FAULT_SAFE || c->session_active || c->lease_armed) {
		*code_out = "fault_recovery_refused_not_idle_fault_with_ref";
		set_code(c, *code_out);
		return 0;
	}
	if (!c->module_ref_held && !c->power_transition_prepared) {
		*code_out = "fault_recovery_refused_not_idle_fault_with_ref";
		set_code(c, *code_out);
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) == 0 && snap_baseline_ok(&snap) &&
	    snap_retained_table_ok(&snap)) {
		reset_session_metadata(c);
		c->state = XLP_STATE_RESTORED_AUTOMATIC;
		c->hardware_auto_verified = true;
		c->fault_requires_review = false;
		c->fault_reason[0] = '\0';
		c->lease_deadline_ms = 0;
		strncpy(c->retained_profile, snap_retained_table_name(&snap),
			sizeof(c->retained_profile) - 1u);
		c->post_cancel_required = true;
		c->release_ref_after_cancel = c->module_ref_held;
		clear_pm_lock_state(c, true);
		c->fault_requires_review = false;
		c->fault_reason[0] = '\0';
		*code_out = "fault_recovery_verified_automatic_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++)
		if (c->cand.expected_table[i] != 0)
			have_expected = true;
	/* First try reconstruction of a fresh custom-active candidate state. */
	if (have_expected) {
		memcpy(expected, c->cand.expected_table, XMG_CAND_TABLE_LEN);
		if (!c->cand_initialized ||
		    c->cand.lifecycle != XMG_LC_CUSTOM_ACTIVE) {
			if (xlp_read_hw_snapshot(c, &cs) == 0 && snap_custom_ok(&cs, expected) &&
			    xmg_cand_init_custom(&c->cand, c->sm_ops, c, cs.ownership, expected) == 0)
				c->cand_initialized = true;
		}
		if (c->cand_initialized) {
			c->explicit_recovery_authorized = true;
			ret = do_restore(c, "explicit_reviewed_fault_recovery", false, code_out);
			c->explicit_recovery_authorized = false;
			if (ret) {
				clear_pm_lock_state(c, true);
				return 0;
			}
		}
	}
	/* If candidate restore was unavailable/failed, handle verified
	 * ownership-held non-custom/partial states with explicit reviewed cleanup. */
	if (xlp_read_hw_snapshot(c, &snap) == 0 && ownership_active_raw(snap.ownership)) {
		c->explicit_recovery_authorized = true;
		(void)reviewed_cleanup_ownership_held(c, code_out);
		c->explicit_recovery_authorized = false;
		return 0;
	}
	if (xlp_read_hw_snapshot(c, &snap) == 0 && snap_baseline_ok(&snap) &&
	    snap_retained_table_ok(&snap)) {
		/* A failed candidate restore attempt may have reached a verified
		 * safe automatic fallback. Clear review only on this explicit path. */
		reset_session_metadata(c);
		c->state = XLP_STATE_RESTORED_AUTOMATIC;
		c->hardware_auto_verified = true;
		c->fault_requires_review = false;
		c->fault_reason[0] = '\0';
		c->lease_deadline_ms = 0;
		strncpy(c->retained_profile, snap_retained_table_name(&snap),
			sizeof(c->retained_profile) - 1u);
		c->post_cancel_required = true;
		c->release_ref_after_cancel = c->module_ref_held;
		clear_pm_lock_state(c, true);
		*code_out = "fault_recovery_verified_automatic_after_restore_attempt";
		set_code(c, *code_out);
		return 0;
	}
	if (!*code_out || !**code_out)
		*code_out = "fault_recovery_refused_state_not_recoverable";
	set_code(c, *code_out);
	return 0;
}

static int cmd_power_transition_prepare(struct xlp *c, const char *arg,
					const char **code_out)
{
	const char *pc = "";
	if (arg && *arg)
		return -1;
	(void)xlp_prepare_userspace_power_transition(c, &pc);
	*code_out = c->last_code[0] ? c->last_code : (pc[0] ? pc : "unknown");
	return 0;
}

static int cmd_power_transition_cancel(struct xlp *c, const char *arg,
				       const char **code_out)
{
	const char *pc = "";
	if (arg && *arg)
		return -1;
	(void)xlp_cancel_userspace_power_transition(c, &pc);
	*code_out = c->last_code[0] ? c->last_code : (pc[0] ? pc : "unknown");
	return 0;
}

int xlp_command(struct xlp *c, const char *cmd, const char *arg,
		const char **code_out)
{
	const char *local_code = "invalid_command";
	int r;
	if (!c || !cmd || !code_out)
		return -1;
	if (strcmp(cmd, "verify_automatic") == 0)
		r = cmd_verify_automatic(c, arg, &local_code);
	else if (strcmp(cmd, "activate") == 0)
		r = cmd_activate(c, arg, &local_code);
	else if (strcmp(cmd, "renew") == 0)
		r = cmd_renew(c, arg, &local_code);
	else if (strcmp(cmd, "restore") == 0)
		r = cmd_restore(c, arg, &local_code);
	else if (strcmp(cmd, "reconcile") == 0)
		r = cmd_reconcile(c, arg, &local_code);
	else if (strcmp(cmd, "fault_release") == 0)
		r = cmd_fault_release(c, arg, &local_code);
	else if (strcmp(cmd, "fault_recovery") == 0)
		r = cmd_fault_recovery(c, arg, &local_code);
	else if (strcmp(cmd, "power_transition_prepare") == 0)
		r = cmd_power_transition_prepare(c, arg, &local_code);
	else if (strcmp(cmd, "power_transition_cancel") == 0)
		r = cmd_power_transition_cancel(c, arg, &local_code);
	else if (strcmp(cmd, "boost_on") == 0)
		r = cmd_boost_set(c, true, arg, &local_code);
	else if (strcmp(cmd, "boost_off") == 0)
		r = cmd_boost_set(c, false, arg, &local_code);
	else if (strcmp(cmd, "status") == 0) {
		local_code = "status_read_only";
		r = 0;
	} else {
		set_code(c, "invalid_command");
		*code_out = "invalid_command";
		return -1;
	}
	if (r < 0) {
		set_code(c, "invalid_command");
		*code_out = "invalid_command";
		return r;
	}
	*code_out = local_code;
	return 0;
}

void xlp_watchdog_expired(struct xlp *c, const char **code_out)
{
	uint64_t now = 0;
	const char *code = "watchdog_not_active";
	if (!c || !code_out)
		return;
	if (!c->lease_armed) {
		*code_out = "watchdog_not_active";
		return;
	}
	if (c->watchdog_claimed || c->post_cancel_required) {
		/* Restore/cancel already owns this window. */
		*code_out = "watchdog_claimed_during_operation";
		return;
	}
	if (!monotonic_ms(c, &now)) {
		/* Clock failure cannot safely renew: fail towards recovery. */
		now = (~(uint64_t)0);
	}
	if (now < c->lease_deadline_ms && c->session_active &&
	    c->state == XLP_STATE_ACTIVE) {
		uint64_t rem = c->lease_deadline_ms - now;
		unsigned int arm_ms = rem > XLP_LEASE_MAX_MS ? XLP_LEASE_MAX_MS :
				      (rem < 100u ? 100u : (unsigned int)rem);
		c->stale_callbacks++;
		if (c->ops && c->ops->watchdog_arm && c->ops->watchdog_arm(c->ctx, arm_ms) == 0) {
			*code_out = "stale_watchdog_callback_rearmed_remaining_lease";
			set_code(c, *code_out);
			return;
		}
		/* rearm failed: proceed fail-closed restore below */
	}
	c->lease_expiry_calls++;
	if (c->cand_initialized && c->module_ref_held) {
		/* Covers both active sessions and activation-fault states where
		 * candidate hardware may still be custom-active. */
		(void)do_restore(c, "lease_expired_watchdog_callback", true, &code);
		*code_out = code;
		return;
	}
	/* Activation ambiguity path without initialized candidate: verify
	 * automatic hardware read-only. A pre-existing fault review flag is
	 * never silently cleared by this fallback. */
	{
		struct xlp_hw_snapshot snap;
		c->lease_armed = false;
		c->lease_deadline_ms = 0;
		if (xlp_read_hw_snapshot(c, &snap) == 0 && snap_baseline_ok(&snap) &&
		    snap_retained_table_ok(&snap)) {
			c->hardware_auto_verified = true;
			reset_session_metadata(c);
			c->retained_profile[0] = '\0';
			strncpy(c->retained_profile, snap_retained_table_name(&snap),
				sizeof(c->retained_profile) - 1u);
			if (c->fault_requires_review) {
				c->state = XLP_STATE_FAULT_SAFE;
				c->release_ref_pending = false;
				*code_out = "watchdog_expiry_auto_verified_fault_review_required";
			} else {
				c->state = XLP_STATE_RESTORED_AUTOMATIC;
				c->release_ref_pending = c->module_ref_held;
				*code_out = "watchdog_expiry_verified_automatic_pending_reconcile";
			}
		} else {
			c->state = XLP_STATE_FAULT_SAFE;
			c->fault_requires_review = true;
			snprintf(c->fault_reason, sizeof(c->fault_reason), "watchdog_expiry_state_not_verified");
			*code_out = "watchdog_expiry_fault_safe_ref_retained";
		}
		set_code(c, *code_out);
	}
}

void xlp_finish_cancel(struct xlp *c, const char **code_out)
{
	if (!c)
		return;
	c->lease_armed = false;
	c->watchdog_claimed = false;
	c->post_cancel_required = false;
	if (c->release_ref_after_cancel) {
		bool release_verified = c->hardware_auto_verified ||
			(c->power_transition_prepared &&
			 (c->pm_pre_suspend_restore_verified ||
			  c->pm_pre_suspend_idle_release_verified));
		if (release_verified && !c->fault_requires_review &&
		    c->state == XLP_STATE_RESTORED_AUTOMATIC && !c->session_active) {
			release_module_ref(c);
			if (c->power_transition_prepared &&
			    !c->fault_requires_review && !c->session_active &&
			    !c->lease_armed && !c->module_ref_held &&
			    !c->release_ref_pending) {
				c->pm_pre_suspend_clean_idle = true;
				c->pm_pre_suspend_restore_verified = false;
				c->pm_pre_suspend_idle_release_verified = false;
				c->hardware_auto_verified = false;
				if (code_out)
					*code_out = "post_cancel_module_ref_released_pre_suspend_clean_idle";
			} else if (strcmp(c->last_code,
					  "restored_automatic_retained_verified:" XLP_THERMAL_HOLD_HAZARD) == 0) {
				if (code_out)
					*code_out = "post_cancel_thermal_hold_verified_automatic";
			} else {
				if (code_out)
					*code_out = "post_cancel_module_ref_released_verified_automatic";
			}
		} else {
			c->fault_requires_review = true;
			c->state = XLP_STATE_FAULT_SAFE;
			c->pm_pre_suspend_clean_idle = false;
			c->pm_pre_suspend_restore_verified = false;
			c->pm_pre_suspend_idle_release_verified = false;
			set_code(c, "post_cancel_release_refused_unsafe_ref_retained");
			if (code_out)
				*code_out = "post_cancel_release_refused_unsafe_ref_retained";
		}
		c->release_ref_after_cancel = false;
		if (code_out && *code_out)
			set_code(c, *code_out);
	} else if (code_out) {
		*code_out = "post_cancel_complete";
		set_code(c, *code_out);
	}
}

static bool xlp_prepare_power_transition_impl(struct xlp *c, bool from_kernel_pm,
					      const char **code_out)
{
	const char *why = "power_transition_prepare";
	const char *code = "";
	struct xlp_hw_snapshot snap;
	char prepared_profile[XLP_PROFILE_MAX];
	bool ok;

	if (!c || !code_out)
		return false;
	prepared_profile[0] = '\0';
	if (c->resume_pending) {
		*code_out = "power_transition_refused_resume_pending";
		set_code(c, *code_out);
		return false;
	}
	if (c->power_transition_prepared) {
		if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review) {
			*code_out = "power_transition_refused_prepared_fault_requires_review";
			set_code(c, *code_out);
			return false;
		}
		if (c->session_active || c->lease_armed || c->module_ref_held ||
		    c->release_ref_pending || c->watchdog_claimed) {
			*code_out = "power_transition_refused_prepared_ref_or_session_unexpected";
			set_code(c, *code_out);
			return false;
		}
		if (!from_kernel_pm && c->pm_phase == XLP_PM_PHASE_KERNEL_PM_ACTIVE) {
			*code_out = "power_transition_prepare_refused_kernel_pm_active_no_writes";
			set_code(c, *code_out);
			return false;
		}
		if (c->pm_phase == XLP_PM_PHASE_NONE) {
			if (from_kernel_pm) {
				c->pm_phase = XLP_PM_PHASE_KERNEL_PM_ACTIVE;
			} else {
				*code_out = "power_transition_prepare_refused_invalid_phase_no_writes";
				set_code(c, *code_out);
				return false;
			}
		}
		if (xlp_read_hw_snapshot(c, &snap) != 0) {
			*code_out = "power_transition_refused_prepared_read_error_no_writes";
			set_code(c, *code_out);
			return false;
		}
		if (snap_auto_acceptable(&snap) ||
		    (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED &&
		     snap_split_anomaly_acceptable(&snap))) {
			c->pm_pre_suspend_clean_idle = true;
			c->hardware_auto_verified = false;
			if (from_kernel_pm) {
				if (c->pm_phase == XLP_PM_PHASE_USERSPACE_PREPARED) {
					c->pm_phase = XLP_PM_PHASE_KERNEL_PM_ACTIVE;
					*code_out = "power_transition_kernel_pm_entry_verified_no_writes";
				} else {
					*code_out = "power_transition_already_prepared_no_writes";
				}
			} else {
				*code_out = "power_transition_userspace_already_prepared_no_writes";
			}
			set_code(c, *code_out);
			return true;
		}
		c->pm_pre_suspend_clean_idle = false;
		*code_out = "power_transition_refused_prepared_state_not_clean";
		set_code(c, *code_out);
		return false;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review) {
		*code_out = "power_transition_refused_fault_safe_requires_review";
		set_code(c, *code_out);
		return false;
	}
	if (!from_kernel_pm &&
	    (c->session_active || c->lease_armed || c->module_ref_held ||
	     c->release_ref_pending || c->watchdog_claimed ||
	     c->state == XLP_STATE_ACTIVE)) {
		*code_out = "power_transition_prepare_refused_userspace_requires_clean_idle_no_writes";
		set_code(c, *code_out);
		return false;
	}
	c->pm_pre_suspend_clean_idle = false;
	c->pm_pre_suspend_restore_verified = false;
	c->pm_pre_suspend_idle_release_verified = false;
	/* Temporary activation lock: set before any active-session restoration
	 * so no new custom activation can race the power transition. */
	c->power_transition_prepared = true;
	c->pm_phase = from_kernel_pm ? XLP_PM_PHASE_KERNEL_PM_ACTIVE :
				      XLP_PM_PHASE_USERSPACE_PREPARED;
	if (from_kernel_pm && c->cand_initialized && c->module_ref_held &&
	    (c->session_active || c->lease_armed)) {
		if (c->state == XLP_STATE_ACTIVE && c->active_profile[0])
			strncpy(prepared_profile, c->active_profile,
				sizeof(prepared_profile) - 1u);
		prepared_profile[sizeof(prepared_profile) - 1u] = '\0';
		ok = do_restore(c, why, false, &code);
		if (!ok) {
			c->pm_pre_suspend_clean_idle = false;
			*code_out = c->last_code;
			set_code(c, *code_out);
			return false;
		}
		c->pm_last_from_custom = prepared_profile[0] != '\0';
		strncpy(c->pm_last_custom_profile, prepared_profile,
			sizeof(c->pm_last_custom_profile) - 1u);
		c->pm_last_custom_profile[sizeof(c->pm_last_custom_profile) - 1u] = '\0';
		c->post_cancel_required = true;
		c->release_ref_after_cancel = true;
		c->release_ref_pending = false;
		c->pm_pre_suspend_restore_verified = true;
		c->hardware_auto_verified = false;
		*code_out = "power_transition_restored_automatic_clean_release_pending_prepared";
		set_code(c, *code_out);
		return true;
	}
	if (c->session_active || c->lease_armed) {
		clear_pm_lock_state(c, true);
		*code_out = "power_transition_refused_active_or_candidate_unavailable";
		set_code(c, *code_out);
		return false;
	}
	if (c->module_ref_held) {
		if (from_kernel_pm &&
		    c->state == XLP_STATE_RESTORED_AUTOMATIC &&
		    c->hardware_auto_verified &&
		    xlp_read_hw_snapshot(c, &snap) == 0 &&
		    snap_auto_acceptable(&snap)) {
			c->pm_last_from_custom = false;
			c->pm_last_custom_profile[0] = '\0';
			c->post_cancel_required = true;
			c->release_ref_after_cancel = true;
			c->release_ref_pending = false;
			c->pm_pre_suspend_idle_release_verified = true;
			c->hardware_auto_verified = false;
			*code_out = "power_transition_idle_clean_release_pending_prepared";
			set_code(c, *code_out);
			return true;
		}
		clear_pm_lock_state(c, true);
		*code_out = "power_transition_refused_ref_without_verified_automatic";
		set_code(c, *code_out);
		return false;
	}
	/* Idle/automatic state (including a previously observed split anomaly):
	 * verify hardware read-only before qualifying the transition. */
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		clear_pm_lock_state(c, true);
		*code_out = "power_transition_refused_pre_suspend_read_error_no_writes";
		set_code(c, *code_out);
		return false;
	}
	if (snap_auto_acceptable(&snap)) {
		c->pm_last_from_custom = false;
		c->pm_last_custom_profile[0] = '\0';
		c->pm_pre_suspend_clean_idle = true;
		c->hardware_auto_verified = false;
		*code_out = from_kernel_pm ? "power_transition_idle_prepared_no_writes" :
					     "power_transition_userspace_prepared_no_writes";
		set_code(c, *code_out);
		return true;
	}
	if (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED &&
	    snap_split_anomaly_acceptable(&snap)) {
		c->pm_last_from_custom = false;
		c->pm_last_custom_profile[0] = '\0';
		c->pm_pre_suspend_clean_idle = true;
		c->hardware_auto_verified = false;
		*code_out = from_kernel_pm ?
			"power_transition_idle_anomaly_state_prepared_readonly_no_writes" :
			"power_transition_userspace_anomaly_state_prepared_readonly_no_writes";
		set_code(c, *code_out);
		return true;
	}
	/* Readable but unknown deviation: fail closed; no writes. */
	c->pm_pre_suspend_clean_idle = false;
	c->hardware_auto_verified = false;
	c->state = XLP_STATE_FAULT_SAFE;
	c->fault_requires_review = true;
	snprintf(c->fault_reason, sizeof(c->fault_reason),
		 "power_transition_pre_suspend_state_not_verified");
	*code_out = "power_transition_refused_pre_suspend_unknown_state_fault_safe_no_writes";
	set_code(c, *code_out);
	return false;
}

bool xlp_prepare_power_transition(struct xlp *c, const char **code_out)
{
	return xlp_prepare_power_transition_impl(c, true, code_out);
}

bool xlp_prepare_userspace_power_transition(struct xlp *c, const char **code_out)
{
	return xlp_prepare_power_transition_impl(c, false, code_out);
}

/* Minimal cancellation for a userspace-prepared early suspend that never
 * entered kernel PM. Never clears while kernel PM/resume verification is
 * active, never clears fault state, never touches EC/registers and never
 * releases activation for 0x28/unknown deviations. Fresh full read-only
 * snapshot required. */
bool xlp_cancel_userspace_power_transition(struct xlp *c, const char **code_out)
{
	struct xlp_hw_snapshot snap;

	if (!c || !code_out)
		return false;
	if (c->resume_pending) {
		*code_out = "power_transition_cancel_refused_resume_pending";
		set_code(c, *code_out);
		return false;
	}
	if (!c->power_transition_prepared) {
		*code_out = "power_transition_cancel_noop_not_prepared";
		set_code(c, *code_out);
		return true;
	}
	if (c->pm_phase == XLP_PM_PHASE_KERNEL_PM_ACTIVE) {
		*code_out = "power_transition_cancel_refused_kernel_pm_in_progress";
		set_code(c, *code_out);
		return false;
	}
	if (c->pm_phase != XLP_PM_PHASE_USERSPACE_PREPARED) {
		*code_out = "power_transition_cancel_refused_invalid_phase";
		set_code(c, *code_out);
		return false;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review) {
		*code_out = "power_transition_cancel_refused_fault_requires_review";
		set_code(c, *code_out);
		return false;
	}
	if (c->session_active || c->lease_armed || c->module_ref_held ||
	    c->release_ref_pending || c->watchdog_claimed) {
		*code_out = "power_transition_cancel_refused_ref_or_session";
		set_code(c, *code_out);
		return false;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		*code_out = "power_transition_cancel_refused_read_error_no_writes";
		set_code(c, *code_out);
		return false;
	}
	if (snap_auto_acceptable(&snap)) {
		clear_pm_lock_state(c, true);
		c->hardware_auto_verified = true;
		if (c->state != XLP_STATE_LOADED_AUTOMATIC)
			c->state = XLP_STATE_RESTORED_AUTOMATIC;
		if (snap.known_profile)
			strncpy(c->retained_profile, snap.known_profile,
				sizeof(c->retained_profile) - 1u);
		else
			strncpy(c->retained_profile, "zero_table",
				sizeof(c->retained_profile) - 1u);
		c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
		*code_out = "power_transition_cancelled_verified_automatic";
		set_code(c, *code_out);
		return true;
	}
	if (c->state == XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED &&
	    snap_split_anomaly_acceptable(&snap)) {
		/* Release only the temporary transition lock; anomaly state keeps
		 * activation blocked and hardware_auto_verified=0. */
		clear_pm_lock_state(c, true);
		c->hardware_auto_verified = false;
		c->state = XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED;
		if (snap.table_zero) {
			strncpy(c->retained_profile, "zero_table",
				sizeof(c->retained_profile) - 1u);
		} else {
			strncpy(c->retained_profile, snap.known_profile,
				sizeof(c->retained_profile) - 1u);
		}
		c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
		*code_out = "power_transition_cancelled_anomaly_state_activation_still_blocked";
		set_code(c, *code_out);
		return true;
	}
	/* Unknown deviation: preserve lock, never release activation, fail closed. */
	c->hardware_auto_verified = false;
	c->pm_pre_suspend_clean_idle = false;
	c->state = XLP_STATE_FAULT_SAFE;
	c->fault_requires_review = true;
	hold_fault_reference(c);
	snprintf(c->fault_reason, sizeof(c->fault_reason),
		 "power_transition_cancel_unexpected_hardware_state");
	*code_out = "power_transition_cancel_refused_unknown_state_fault_safe_no_writes";
	set_code(c, *code_out);
	return false;
}

static bool snapshot_baseline_acceptable(const struct xlp_hw_snapshot *snap)
{
	return snap_auto_acceptable(snap);
}

static void hold_fault_reference(struct xlp *c)
{
	/* Preserve unload protection after a failed post-resume verification;
	 * this is not used for the observation-only split-anomaly class. */
	if (!c->module_ref_held && c->ops && c->ops->module_get) {
		if (c->ops->module_get(c->ctx)) {
			c->module_ref_held = true;
			c->release_ref_pending = false;
		}
	}
}

static void resume_verification_fault(struct xlp *c, const char **code_out)
{
	c->hardware_auto_verified = false;
	c->resume_pending = false;
	c->pm_pre_suspend_clean_idle = false;
	c->state = XLP_STATE_FAULT_SAFE;
	c->fault_requires_review = true;
	hold_fault_reference(c);
	snprintf(c->fault_reason, sizeof(c->fault_reason),
		 "power_transition_resume_fresh_verification_failed");
	*code_out = "power_transition_complete_failed_resume_fresh_verify_fault";
	set_code(c, *code_out);
}

static void resume_verification_complete(struct xlp *c,
					 const struct xlp_hw_snapshot *snap,
					 const char **code_out)
{
	c->resume_pending = false;
	c->hardware_auto_verified = true;
	clear_pm_lock_state(c, false);
	if (c->state == XLP_STATE_LOADED_AUTOMATIC) {
		/* keep initial state */
	} else {
		c->state = XLP_STATE_RESTORED_AUTOMATIC;
	}
	if (snap->known_profile)
		strncpy(c->retained_profile, snap->known_profile,
			sizeof(c->retained_profile) - 1u);
	else
		strncpy(c->retained_profile, "zero_table",
			sizeof(c->retained_profile) - 1u);
	c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
	c->pm_transition_generation++;
	*code_out = "power_transition_completed_automatic_fresh_verified";
	set_code(c, *code_out);
}

static void resume_verification_anomaly(struct xlp *c,
					const struct xlp_hw_snapshot *snap,
					const char **code_out)
{
	reset_session_metadata(c);
	c->resume_pending = false;
	clear_pm_lock_state(c, false);
	c->hardware_auto_verified = false;
	c->lease_armed = false;
	c->lease_deadline_ms = 0;
	c->fault_requires_review = false;
	c->fault_reason[0] = '\0';
	c->state = XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED;
	if (snap->table_zero) {
		strncpy(c->retained_profile, "zero_table",
			sizeof(c->retained_profile) - 1u);
	} else {
		strncpy(c->retained_profile, snap->known_profile,
			sizeof(c->retained_profile) - 1u);
	}
	c->retained_profile[sizeof(c->retained_profile) - 1u] = '\0';
	c->pm_transition_generation++;
	*code_out = "automatic_observed_split_anomaly_activation_blocked";
	set_code(c, *code_out);
}

/* Complete verification from one successful full hardware snapshot.
 * Exact baseline => verified automatic. Exact split anomaly + proven clean
 * pre-suspend transition => observation-only activation-blocked state.
 * Everything else (including held refs/unknown deviations/read errors) stays
 * fault_safe; no EC write or automatic register correction occurs here. */
static bool complete_resume_snapshot(struct xlp *c,
				     const struct xlp_hw_snapshot *snap,
				     const char **code_out)
{
	if (snapshot_baseline_acceptable(snap)) {
		resume_verification_complete(c, snap, code_out);
		return true;
	}
	if (snap_split_anomaly_acceptable(snap) &&
	    pre_suspend_clean_transition_ok(c)) {
		resume_verification_anomaly(c, snap, code_out);
		return true;
	}
	resume_verification_fault(c, code_out);
	return false;
}

bool xlp_complete_power_transition(struct xlp *c, const char **code_out)
{
	struct xlp_hw_snapshot snap;
	uint64_t now = 0;

	if (!c || !code_out)
		return false;
	if (!c->power_transition_prepared) {
		*code_out = "power_transition_complete_noop_not_prepared";
		set_code(c, *code_out);
		return true;
	}
	if (c->pm_phase != XLP_PM_PHASE_KERNEL_PM_ACTIVE) {
		*code_out = "power_transition_complete_refused_userspace_prepared_not_in_kernel_pm";
		set_code(c, *code_out);
		return false;
	}
	if (c->resume_pending) {
		*code_out = "power_transition_resume_pending_already";
		set_code(c, *code_out);
		return true;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review) {
		c->hardware_auto_verified = false;
		*code_out = "power_transition_complete_refused_fault_requires_review";
		set_code(c, *code_out);
		return false;
	}
	if (c->session_active || c->lease_armed) {
		c->hardware_auto_verified = false;
		*code_out = "power_transition_complete_refused_active_session";
		set_code(c, *code_out);
		return false;
	}
	if (c->module_ref_held || c->release_ref_pending || c->watchdog_claimed) {
		c->hardware_auto_verified = false;
		*code_out = "power_transition_complete_refused_held_ref";
		set_code(c, *code_out);
		return false;
	}
	if (xlp_read_hw_snapshot(c, &snap) != 0) {
		if (c->resume_checks_max > 0u && c->resume_budget_ms > 0u &&
		    c->ops && c->ops->monotonic_ms && c->ops->monotonic_ms(c->ctx) &&
		    (now = c->ops->monotonic_ms(c->ctx)) != 0u) {
			c->hardware_auto_verified = false;
			c->resume_pending = true;
			c->resume_started_ms = now;
			c->resume_checks_attempted = 1u;
			*code_out = "power_transition_resume_pending_ec_read_retry_no_writes";
			set_code(c, *code_out);
			return true;
		}
		resume_verification_fault(c, code_out);
		return false;
	}
	return complete_resume_snapshot(c, &snap, code_out);
}

/* Returns 1 when verification completed (success or noop), 0 while still
 * pending within budget, -1 when the bounded verification failed closed.
 * The monotonic clock is read again after every hardware snapshot attempt so
 * a slow/blocking EC read that crosses the deadline cannot be accepted as a
 * successful verification. Hardware reads themselves cannot be preempted. */
int xlp_resume_check_step(struct xlp *c, const char **code_out)
{
	struct xlp_hw_snapshot snap;
	uint64_t now_before = 0;
	uint64_t now_after = 0;
	int snap_rc;

	if (!c || !code_out)
		return -1;
	if (!c->resume_pending) {
		*code_out = "resume_check_noop_not_pending";
		set_code(c, *code_out);
		return 1;
	}
	if (!c->ops || !c->ops->monotonic_ms ||
	    !c->ops->monotonic_ms(c->ctx) ||
	    (now_before = c->ops->monotonic_ms(c->ctx)) == 0u) {
		resume_verification_fault(c, code_out);
		return -1;
	}
	if (c->state == XLP_STATE_FAULT_SAFE || c->fault_requires_review ||
	    c->session_active || c->lease_armed || c->module_ref_held ||
	    c->release_ref_pending || c->watchdog_claimed) {
		resume_verification_fault(c, code_out);
		return -1;
	}
	if (c->resume_started_ms == 0u || now_before < c->resume_started_ms ||
	    now_before - c->resume_started_ms >= c->resume_budget_ms ||
	    c->resume_checks_attempted >= c->resume_checks_max) {
		resume_verification_fault(c, code_out);
		return -1;
	}
	c->resume_checks_attempted++;
	snap_rc = xlp_read_hw_snapshot(c, &snap);
	if (!c->ops || !c->ops->monotonic_ms ||
	    !c->ops->monotonic_ms(c->ctx) ||
	    (now_after = c->ops->monotonic_ms(c->ctx)) == 0u ||
	    now_before < c->resume_started_ms || now_after < now_before ||
	    now_after < c->resume_started_ms ||
	    now_after - c->resume_started_ms >= c->resume_budget_ms) {
		resume_verification_fault(c, code_out);
		return -1;
	}
	if (snap_rc != 0) {
		if (c->resume_checks_attempted >= c->resume_checks_max ||
		    now_after - c->resume_started_ms >= c->resume_budget_ms) {
			resume_verification_fault(c, code_out);
			return -1;
		}
		c->hardware_auto_verified = false;
		*code_out = "power_transition_resume_check_pending_retry_no_writes";
		set_code(c, *code_out);
		return 0;
	}
	return complete_resume_snapshot(c, &snap, code_out) ? 1 : -1;
}

int xlp_read_telemetry(struct xlp *c, struct xlp_telemetry *t)
{
	uint8_t et = 0, gc = 0, p1 = 0, p2 = 0, h = 0, l = 0, sh = 0, sl = 0;
	if (!c || !t || !c->ops || !c->ops->ecrr)
		return -1;
	memset(t, 0, sizeof(*t));
	if (c->ops->ecrr(c->ctx, 0x043eu, &et) < 0 ||
	    c->ops->ecrr(c->ctx, 0x044fu, &gc) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075bu, &p1) < 0 ||
	    c->ops->ecrr(c->ctx, 0x075cu, &p2) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0464u, &h) < 0 ||
	    c->ops->ecrr(c->ctx, 0x0465u, &l) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046cu, &sh) < 0 ||
	    c->ops->ecrr(c->ctx, 0x046du, &sl) < 0)
		return -1;
	t->valid = true;
	t->ec_temp_raw = et;
	t->ec_gpu_candidate_raw = gc;
	t->pwm_primary = p1;
	t->pwm_secondary = p2;
	t->rpm_primary = ((unsigned int)h << 8) | l;
	t->rpm_secondary = ((unsigned int)sh << 8) | sl;
	return 0;
}

const char *xlp_state_name(enum xlp_state s)
{
	switch (s) {
	case XLP_STATE_LOADED_AUTOMATIC: return "loaded_automatic";
	case XLP_STATE_ACTIVE: return "controlled_active";
	case XLP_STATE_RESTORED_AUTOMATIC: return "recovered_automatic";
	case XLP_STATE_FAULT_SAFE: return "fault_safe";
	case XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED:
		return "automatic_observed_split_anomaly_activation_blocked";
	}
	return "unknown";
}

const char *xlp_entry_kind_name(enum xlp_entry_kind k)
{
	switch (k) {
	case XLP_ENTRY_FAST_REENTRY_3W: return "fast_reentry_3w";
	case XLP_ENTRY_PROFILE_TRANSITION_99W: return "profile_transition_99w";
	case XLP_ENTRY_ZERO_TABLE_ENTRY_99W: return "zero_table_entry_99w";
	case XLP_ENTRY_NONE: return "none";
	}
	return "unknown";
}

const char *xlp_pm_phase_name(enum xlp_pm_phase p)
{
	switch (p) {
	case XLP_PM_PHASE_USERSPACE_PREPARED: return "userspace_prepared";
	case XLP_PM_PHASE_KERNEL_PM_ACTIVE: return "kernel_pm_active";
	case XLP_PM_PHASE_NONE: return "none";
	}
	return "unknown";
}
