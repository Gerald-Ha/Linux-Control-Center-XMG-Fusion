/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/*
 * Retained-table recovery state machine used by the productive
 * xmg_fan_lifecycle kernel module.
 *
 * Software lock/mutex and firmware ownership are deliberately distinct:
 * normal/fallback phases require fresh ECRR(0x0741) verifying bit0 held and
 * preserved other bits before writes/release. The only write while cached
 * ownership is released is the narrowly guarded cleanup reacquire, after a
 * fresh exact-state readback. Any failed/ambiguous ownership read issues no
 * further fallback/release write; prior attempted writes stay accounted.
 */
#include "xmg_retained_candidate.h"

#include <string.h>
#include "../../tools/p2a_ownership/p2d_fan_table_state.h"

static bool is_terminal(const struct xmg_cand *c)
{
	return c->lifecycle == XMG_LC_TERMINAL_FAILED_HELD ||
	       c->lifecycle == XMG_LC_TERMINAL_AMBIGUOUS;
}

enum xmg_own_class { XMG_OWN_CLASS_UNEXPECTED = 0, XMG_OWN_CLASS_INACTIVE,
		     XMG_OWN_CLASS_ACTIVE };

static enum xmg_own_class ownership_class(uint8_t raw)
{
	if (raw == 0x00u || raw == 0x04u)
		return XMG_OWN_CLASS_INACTIVE;
	if (raw == 0x01u || raw == 0x05u)
		return XMG_OWN_CLASS_ACTIVE;
	return XMG_OWN_CLASS_UNEXPECTED;
}

static int cand_read_reg(struct xmg_cand *c, uint16_t addr, uint8_t *out)
{
	if (!c->ops || !c->ops->ecrr)
		return -1;
	return c->ops->ecrr(c->ctx, addr, out);
}

static int cand_write_reg(struct xmg_cand *c, uint16_t addr, uint8_t value)
{
	if (!c->ops || !c->ops->ecrw)
		return -1;
	if (!c->kernel_lock_held || !c->operation_in_progress ||
	    is_terminal(c) || c->ownership != XMG_OWN_HELD)
		return -1;
	c->writes_total++;
	return c->ops->ecrw(c->ctx, addr, value);
}

static bool cand_claim_watchdog(struct xmg_cand *c)
{
	if (!c->ops || !c->ops->claim_watchdog_for_release)
		return true;
	return c->ops->claim_watchdog_for_release(c->ctx);
}

static bool cand_disarm_watchdog(struct xmg_cand *c)
{
	if (!c->ops || !c->ops->disarm_watchdog_after_release)
		return true;
	return c->ops->disarm_watchdog_after_release(c->ctx);
}

static int cand_write_reacquire(struct xmg_cand *c, uint8_t value)
{
	if (!c->ops || !c->ops->ecrw || !c->kernel_lock_held ||
	    !c->operation_in_progress || is_terminal(c) ||
	    c->ownership != XMG_OWN_RELEASED ||
	    c->lifecycle != XMG_LC_CLEANUP_REACQUIRE ||
	    (value & XMG_CAND_OWN_BIT) == 0 ||
	    (value & (uint8_t)~XMG_CAND_OWN_BIT) != c->known_other_bits)
		return -1;
	c->writes_total++;
	return c->ops->ecrw(c->ctx, XMG_CAND_REG_OWNERSHIP, value);
}

static int read_verify_owner(struct xmg_cand *c, uint8_t *raw_out,
			     bool *read_error)
{
	uint8_t raw = 0;
	int ret;
	*read_error = false;
	ret = cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &raw);
	if (ret < 0) {
		*read_error = true;
		return -1;
	}
	if (raw_out)
		*raw_out = raw;
	if (ownership_class(raw) != XMG_OWN_CLASS_ACTIVE)
		return 1;
	return 0;
}

static void terminal_ambiguous(struct xmg_cand *c)
{
	c->ownership = XMG_OWN_UNKNOWN;
	c->lifecycle = XMG_LC_TERMINAL_AMBIGUOUS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_DISARMED;
}

static void terminal_failed_held(struct xmg_cand *c)
{
	c->ownership = XMG_OWN_HELD;
	c->lifecycle = XMG_LC_TERMINAL_FAILED_HELD;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_DISARMED;
}

/* 0 = exact match, 1 = mismatch, -1 = EC read error. */
static int check_table_bytes(struct xmg_cand *c, const uint8_t *expected)
{
	uint8_t b;
	unsigned int i;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (cand_read_reg(c, (uint16_t)(XMG_CAND_TABLE_BASE + i), &b) < 0)
			return -1;
		if (b != expected[i])
			return 1;
	}
	return 0;
}

static bool verify_table_bytes(struct xmg_cand *c, const uint8_t *expected)
{
	return check_table_bytes(c, expected) == 0;
}

static int cand_split_rmw(struct xmg_cand *c, bool enable, uint8_t *after_out);
static int cand_split_disable(struct xmg_cand *c, uint8_t *after_out);

static void emergency_zero_fallback_inner(struct xmg_cand *c)
{
	bool read_error = false;
	int vr;
	uint8_t b, cur, target;
	unsigned int i;
	static const uint8_t zero_table[XMG_CAND_TABLE_LEN] = {0};

	if (is_terminal(c))
		return;
	if (c->ownership != XMG_OWN_HELD) {
		terminal_ambiguous(c);
		return;
	}
	/* Fresh firmware ownership verification before any emergency write. */
	vr = read_verify_owner(c, NULL, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		return;
	}
	c->operation_in_progress = true;
	c->watchdog = XMG_WD_RELEASE_CLAIMED;
	if (cand_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_DISABLED) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_DISABLED ||
	    cand_split_disable(c, NULL) != 0) {
		terminal_failed_held(c);
		return;
	}
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (cand_write_reg(c, (uint16_t)(XMG_CAND_TABLE_BASE + i),
				   zero_table[i]) < 0) {
			c->table_state = XMG_TABLE_PARTIAL;
			terminal_failed_held(c);
			return;
		}
	}
	if (!verify_table_bytes(c, zero_table)) {
		c->table_state = XMG_TABLE_PARTIAL;
		terminal_failed_held(c);
		return;
	}
	/* Fresh ownership before release; failure = no write. */
	vr = read_verify_owner(c, &cur, &read_error);
	if (vr != 0) {
		c->table_state = XMG_TABLE_ORIGINAL_ZERO;
		terminal_ambiguous(c);
		return;
	}
	target = (uint8_t)(cur & (uint8_t)~XMG_CAND_OWN_BIT);
	if (cand_write_reg(c, XMG_CAND_REG_OWNERSHIP, target) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0 ||
	    ownership_class(b) != XMG_OWN_CLASS_INACTIVE) {
		c->table_state = XMG_TABLE_ORIGINAL_ZERO;
		terminal_ambiguous(c);
		return;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->ownership = XMG_OWN_RELEASED;
	c->table_state = XMG_TABLE_ORIGINAL_ZERO;
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_CLEANED_RELEASED;
	c->session_policy = XMG_POLICY_NORMAL_ARM_ALLOWED;
	c->cleanup_table_zero_verified = true;
}

static void emergency_zero_fallback(struct xmg_cand *c)
{
	bool prev = c->operation_in_progress;
	emergency_zero_fallback_inner(c);
	c->operation_in_progress = prev;
}

static int cand_entry_write_reg(struct xmg_cand *c, uint16_t addr, uint8_t value)
{
	if (!c->ops || !c->ops->ecrw || !c->kernel_lock_held ||
	    !c->operation_in_progress || is_terminal(c) ||
	    c->lifecycle != XMG_LC_ENTRY_IN_PROGRESS)
		return -1;
	if (addr == XMG_CAND_REG_OWNERSHIP) {
		/* Exactly one masked activation write before ownership is held. */
		if (c->ownership != XMG_OWN_UNKNOWN)
			return -1;
	} else if (c->ownership != XMG_OWN_HELD) {
		return -1;
	}
	c->writes_total++;
	return c->ops->ecrw(c->ctx, addr, value);
}

/* Bit-selective split-table control: only bit7 is changed; all other bits
 * including firmware-owned bit3 are read-modify-written unchanged and
 * verified identical on readback. Only exact allowlisted auto/active bytes
 * are accepted. Any read/write/foreign-bit mismatch fails closed. */
static int cand_split_rmw(struct xmg_cand *c, bool enable, uint8_t *after_out)
{
	uint8_t cur = 0, target = 0, b = 0;

	if (cand_read_reg(c, XMG_CAND_REG_SPLIT, &cur) < 0)
		return -1;
	if (enable) {
		if (!xmg_cand_split_rest_valid(cur))
			return -1;
		target = xmg_cand_split_enable_rmw(cur);
		if (!xmg_cand_split_enabled_valid(target))
			return -1;
	} else {
		if (!xmg_cand_split_enabled_valid(cur))
			return -1;
		target = xmg_cand_split_disable_rmw(cur);
		if (!xmg_cand_split_rest_valid(target))
			return -1;
	}
	if ((target & XMG_CAND_SPLIT_FOREIGN_MASK) !=
	    (cur & XMG_CAND_SPLIT_FOREIGN_MASK))
		return -1;
	if (cand_write_reg(c, XMG_CAND_REG_SPLIT, target) < 0)
		return -1;
	if (cand_read_reg(c, XMG_CAND_REG_SPLIT, &b) < 0 || b != target ||
	    (b & XMG_CAND_SPLIT_FOREIGN_MASK) != (cur & XMG_CAND_SPLIT_FOREIGN_MASK))
		return -1;
	if (after_out)
		*after_out = b;
	return 0;
}

/* Restore split to an allowlisted automatic baseline. Already-restored exact
 * values (including foreign bit3 preserved) are verified without a write; an
 * enabled allowlisted value is bit7-cleared via RMW; anything else fails. */
static int cand_split_disable(struct xmg_cand *c, uint8_t *after_out)
{
	uint8_t cur = 0, b = 0;

	if (cand_read_reg(c, XMG_CAND_REG_SPLIT, &cur) < 0)
		return -1;
	if (xmg_cand_split_rest_valid(cur)) {
		/* Already at an allowlisted automatic target: rewrite the exact
		 * current byte (preserving foreign bits) and verify readback, keeping
		 * restoration write accounting and detecting a stuck/write-failing EC. */
		if (cand_write_reg(c, XMG_CAND_REG_SPLIT, cur) < 0)
			return -1;
		if (cand_read_reg(c, XMG_CAND_REG_SPLIT, &b) < 0 || b != cur ||
		    (b & XMG_CAND_SPLIT_FOREIGN_MASK) !=
		    (cur & XMG_CAND_SPLIT_FOREIGN_MASK))
			return -1;
		if (after_out)
			*after_out = b;
		return 0;
	}
	if (!xmg_cand_split_enabled_valid(cur))
		return -1;
	return cand_split_rmw(c, false, after_out);
}

static int cand_entry_rollback(struct xmg_cand *c, const char *clean_code,
			       const char *terminal_code, const char **code_out)
{
	/* Any partial activation after ownership write must attempt bounded
	 * zero-table/split/mode/ownership fallback under the live watchdog. */
	c->ownership = XMG_OWN_HELD;
	emergency_zero_fallback(c);
	c->operation_in_progress = false;
	if (c->lifecycle == XMG_LC_CLEANED_RELEASED) {
		*code_out = clean_code ? clean_code :
			"entry_failed_rolled_back_zero_verified";
	} else {
		/* Preserve the concrete failure stage; product wraps this in
		 * fault_safe_activation_failed_ref_retained:<code>. */
		*code_out = terminal_code ? terminal_code :
			"entry_failed_terminal_ref_retained";
	}
	return 0;
}

int xmg_cand_enter_custom_active(struct xmg_cand *c,
				 const struct xmg_cand_hw_ops *ops, void *ctx,
				 const uint8_t expected_table[XMG_CAND_TABLE_LEN],
				 const char **code_out)
{
	uint8_t own = 0, mode = 0, split = 0, ctrl = 0, support = 0, b = 0;
	uint8_t target = 0;
	unsigned int i;
	unsigned long long start_writes;
	bool lock_held;
	int ret;

	if (!c || !ops || !ops->ecrr || !ops->ecrw || !expected_table || !code_out)
		return -1;
	*code_out = "entry_precondition_failed";
	if (!c->kernel_lock_held)
		return -1;
	lock_held = c->kernel_lock_held;
	if (c->operation_in_progress || is_terminal(c))
		return -1;
	if (xmg_known_profile_validate(expected_table) != 0 &&
	    (p2d_native_curve_validate(expected_table) != 0 ||
	     p2d_native_curve_endpoint_validate(expected_table) != 0)) {
		*code_out = "entry_refused_table_not_reviewed_native_curve";
		return -1;
	}
	if (ops->ecrr(ctx, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_MODE, &mode) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_CTRL, &ctrl) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SUPPORT, &support) < 0) {
		*code_out = "entry_refused_baseline_read_error";
		return -1;
	}
	if (ownership_class(own) != XMG_OWN_CLASS_INACTIVE) {
		*code_out = "entry_refused_ownership_not_inactive";
		return -1;
	}
	if (mode != XMG_CAND_MODE_DISABLED) {
		*code_out = "entry_refused_mode_not_disabled";
		return -1;
	}
	if (!xmg_cand_split_rest_valid(split)) {
		*code_out = "entry_refused_split_not_baseline";
		return -1;
	}
	if (ctrl != XMG_CAND_CTRL_BASELINE || support != XMG_CAND_SUPPORT_BASELINE) {
		*code_out = "entry_refused_control_baseline_mismatch";
		return -1;
	}
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (ops->ecrr(ctx, (uint16_t)(XMG_CAND_TABLE_BASE + i), &b) < 0) {
			*code_out = "entry_refused_table_read_error";
			return -1;
		}
		if (b != 0) {
			*code_out = "entry_refused_table_not_original_zero";
			return -1;
		}
	}

	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->kernel_lock_held = lock_held;
	memcpy(c->expected_table, expected_table, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	c->known_other_bits = (uint8_t)(own & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_UNKNOWN;
	c->table_state = XMG_TABLE_UNKNOWN;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->watchdog = XMG_WD_ARMED;
	c->lifecycle = XMG_LC_ENTRY_IN_PROGRESS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->operation_in_progress = true;
	start_writes = c->writes_total;

	/* 1. Masked ownership activation preserving firmware-managed other bits. */
	target = (uint8_t)((own & (uint8_t)~XMG_CAND_OWN_BIT) | XMG_CAND_OWN_BIT);
	ret = cand_entry_write_reg(c, XMG_CAND_REG_OWNERSHIP, target);
	if (ret < 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "entry_failed_ownership_write_terminal_ref_retained";
		return 0;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0 ||
	    ownership_class(b) != XMG_OWN_CLASS_ACTIVE) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "entry_failed_ownership_readback_terminal_ref_retained";
		return 0;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->known_other_bits = (uint8_t)(b & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_HELD;

	/* 2. Bit-selectively enable split table mode (set bit7, preserve all
	 * other bits including bit3) with fresh readback. */
	if (cand_split_rmw(c, true, &b) != 0) {
		*code_out = "entry_failed_split_terminal_ref_retained";
		return cand_entry_rollback(c, "entry_failed_split_rolled_back_zero_verified",
					   "entry_failed_split_terminal_ref_retained", code_out);
	}

	/* 3. Write the complete 96-byte validated native table in physically
	 * verified row-interleaved order while mode remains disabled. */
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		uint8_t off = p2c_fan_table_write_offset(i);
		if (cand_entry_write_reg(c,
				(uint16_t)(XMG_CAND_TABLE_BASE + off),
				c->expected_table[off]) < 0) {
			*code_out = "entry_failed_table_write_terminal_ref_retained";
			return cand_entry_rollback(c,
				"entry_failed_table_write_rolled_back_zero_verified",
				"entry_failed_table_write_terminal_ref_retained", code_out);
		}
	}
	if (check_table_bytes(c, c->expected_table) != 0) {
		c->table_state = XMG_TABLE_PARTIAL;
		*code_out = "entry_failed_table_verify_terminal_ref_retained";
		return cand_entry_rollback(c,
			"entry_failed_table_verify_rolled_back_zero_verified",
			"entry_failed_table_verify_terminal_ref_retained", code_out);
	}

	/* 4. Enable custom fan control last (0x07C6 0x00 -> 0x04). */
	if (cand_entry_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_CUSTOM) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_CUSTOM) {
		*code_out = "entry_failed_custom_enable_terminal_ref_retained";
		return cand_entry_rollback(c,
			"entry_failed_custom_enable_rolled_back_zero_verified",
			"entry_failed_custom_enable_terminal_ref_retained", code_out);
	}

	/* 5. Fresh complete custom-active verification. */
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ownership_class(own) != XMG_OWN_CLASS_ACTIVE ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &mode) < 0 ||
	    mode != XMG_CAND_MODE_CUSTOM ||
	    cand_read_reg(c, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    !xmg_cand_split_enabled_valid(split) ||
	    check_table_bytes(c, c->expected_table) != 0) {
		*code_out = "entry_failed_final_verify_terminal_ref_retained";
		return cand_entry_rollback(c,
			"entry_failed_final_verify_rolled_back_zero_verified",
			"entry_failed_final_verify_terminal_ref_retained", code_out);
	}
	if ((c->writes_total - start_writes) != XMG_CAND_ENTRY_NORMAL_WRITES) {
		*code_out = "entry_failed_write_accounting_terminal_ref_retained";
		return cand_entry_rollback(c,
			"entry_failed_write_accounting_rolled_back_zero_verified",
			"entry_failed_write_accounting_terminal_ref_retained", code_out);
	}
	c->ownership = XMG_OWN_HELD;
	c->table_state = XMG_TABLE_CONFIGURED;
	c->lifecycle = XMG_LC_CUSTOM_ACTIVE;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_ARMED;
	c->operation_in_progress = false;
	*code_out = "entry_custom_active_verified";
	return 0;
}

static int profile_entry_rollback(struct xmg_cand *c,
				  const uint8_t previous_table[XMG_CAND_TABLE_LEN],
				  const char *fail_code, const char **code_out)
{
	bool read_error = false;
	int vr;
	uint8_t b, cur, target;
	unsigned int i;

	if (!c || !previous_table || is_terminal(c)) {
		*code_out = "profile_transition_failed_rollback_not_attempted_terminal_ref_retained";
		return 0;
	}
	if (c->ownership != XMG_OWN_HELD) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_ownership_not_verified_ref_retained";
		return 0;
	}
	vr = read_verify_owner(c, NULL, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_ownership_not_verified_ref_retained";
		return 0;
	}
	c->operation_in_progress = true;
	c->watchdog = XMG_WD_RELEASE_CLAIMED;
	/* Bounded rollback restores the exact known previous retained table while
	 * custom control is disabled, verifies it, then releases only ownership
	 * freshly verified owned by this operation.  Never releases foreign
	 * ownership and never zeroes the retained table as a side effect. */
	if (cand_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_DISABLED) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_DISABLED ||
	    cand_split_disable(c, NULL) != 0) {
		terminal_failed_held(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_control_write_ref_retained";
		return 0;
	}
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		uint8_t off = p2c_fan_table_write_offset(i);
		if (cand_write_reg(c, (uint16_t)(XMG_CAND_TABLE_BASE + off),
				   previous_table[off]) < 0) {
			c->table_state = XMG_TABLE_PARTIAL;
			terminal_failed_held(c);
			c->operation_in_progress = false;
			*code_out = "profile_transition_failed_rollback_table_write_ref_retained";
			return 0;
		}
	}
	if (!verify_table_bytes(c, previous_table)) {
		c->table_state = XMG_TABLE_PARTIAL;
		terminal_failed_held(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_table_verify_ref_retained";
		return 0;
	}
	vr = read_verify_owner(c, &cur, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_ownership_recheck_ref_retained";
		return 0;
	}
	target = (uint8_t)(cur & (uint8_t)~XMG_CAND_OWN_BIT);
	if (cand_write_reg(c, XMG_CAND_REG_OWNERSHIP, target) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_release_write_ref_retained";
		return 0;
	}
	if (ownership_class(b) != XMG_OWN_CLASS_INACTIVE) {
		if (ownership_class(b) == XMG_OWN_CLASS_ACTIVE)
			terminal_failed_held(c);
		else
			terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_rollback_release_not_verified_ref_retained";
		return 0;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	memcpy(c->expected_table, previous_table, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	c->ownership = XMG_OWN_RELEASED;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_RELEASED_RETAINED;
	c->session_policy = XMG_POLICY_CLEANUP_REQUIRED;
	c->cleanup_marker_required = true;
	c->operation_in_progress = false;
	*code_out = fail_code ? fail_code :
		"profile_transition_failed_rolled_back_previous_retained_verified";
	return 0;
}

int xmg_cand_enter_custom_active_from_retained(struct xmg_cand *c,
	const struct xmg_cand_hw_ops *ops, void *ctx,
	const uint8_t previous_table[XMG_CAND_TABLE_LEN],
	const uint8_t target_table[XMG_CAND_TABLE_LEN],
	const char **code_out)
{
	uint8_t own = 0, mode = 0, split = 0, ctrl = 0, support = 0, b = 0;
	uint8_t target = 0;
	unsigned int i;
	unsigned long long start_writes;
	bool lock_held;
	int ret;

	if (!c || !ops || !ops->ecrr || !ops->ecrw || !previous_table ||
	    !target_table || !code_out)
		return -1;
	*code_out = "profile_transition_precondition_failed";
	if (!c->kernel_lock_held)
		return -1;
	lock_held = c->kernel_lock_held;
	if (c->operation_in_progress || is_terminal(c))
		return -1;
	if (xmg_known_profile_validate(previous_table) != 0 &&
	    p2d_native_curve_validate(previous_table) != 0) {
		*code_out = "profile_transition_refused_previous_profile_unknown";
		return -1;
	}
	if (xmg_known_profile_validate(target_table) != 0 &&
	    (p2d_native_curve_validate(target_table) != 0 ||
	     p2d_native_curve_endpoint_validate(target_table) != 0)) {
		*code_out = "profile_transition_refused_target_profile_unknown";
		return -1;
	}
	if (memcmp(previous_table, target_table, XMG_CAND_TABLE_LEN) == 0) {
		*code_out = "profile_transition_refused_same_profile";
		return -1;
	}
	if (ops->ecrr(ctx, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_MODE, &mode) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_CTRL, &ctrl) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SUPPORT, &support) < 0) {
		*code_out = "profile_transition_refused_baseline_read_error";
		return -1;
	}
	if (ownership_class(own) != XMG_OWN_CLASS_INACTIVE) {
		*code_out = "profile_transition_refused_ownership_not_inactive";
		return -1;
	}
	if (mode != XMG_CAND_MODE_DISABLED) {
		*code_out = "profile_transition_refused_mode_not_disabled";
		return -1;
	}
	if (!xmg_cand_split_rest_valid(split)) {
		*code_out = "profile_transition_refused_split_not_baseline";
		return -1;
	}
	if (ctrl != XMG_CAND_CTRL_BASELINE || support != XMG_CAND_SUPPORT_BASELINE) {
		*code_out = "profile_transition_refused_control_baseline_mismatch";
		return -1;
	}
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (ops->ecrr(ctx, (uint16_t)(XMG_CAND_TABLE_BASE + i), &b) < 0) {
			*code_out = "profile_transition_refused_table_read_error";
			return -1;
		}
		if (b != previous_table[i]) {
			*code_out = "profile_transition_refused_table_not_exact_previous";
			return -1;
		}
	}

	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->kernel_lock_held = lock_held;
	c->known_other_bits = (uint8_t)(own & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_UNKNOWN;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->watchdog = XMG_WD_ARMED;
	c->lifecycle = XMG_LC_ENTRY_IN_PROGRESS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->operation_in_progress = true;
	start_writes = c->writes_total;

	/* 1. Masked ownership activation preserving firmware-managed other bits. */
	target = (uint8_t)((own & (uint8_t)~XMG_CAND_OWN_BIT) | XMG_CAND_OWN_BIT);
	ret = cand_entry_write_reg(c, XMG_CAND_REG_OWNERSHIP, target);
	if (ret < 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_ownership_write_terminal_ref_retained";
		return 0;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0 ||
	    ownership_class(b) != XMG_OWN_CLASS_ACTIVE) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "profile_transition_failed_ownership_readback_terminal_ref_retained";
		return 0;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->known_other_bits = (uint8_t)(b & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_HELD;

	/* 2. Bit-selectively enable split table mode (preserve foreign bits). */
	if (cand_split_rmw(c, true, &b) != 0) {
		return profile_entry_rollback(c, previous_table,
			"profile_transition_failed_split_rolled_back_previous_retained_verified",
			code_out);
	}

	/* 3. Write complete target known profile in verified row-interleaved order. */
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		uint8_t off = p2c_fan_table_write_offset(i);
		if (cand_entry_write_reg(c,
				(uint16_t)(XMG_CAND_TABLE_BASE + off),
				target_table[off]) < 0) {
			return profile_entry_rollback(c, previous_table,
				"profile_transition_failed_table_write_rolled_back_previous_retained_verified",
				code_out);
		}
	}
	if (check_table_bytes(c, target_table) != 0) {
		c->table_state = XMG_TABLE_PARTIAL;
		return profile_entry_rollback(c, previous_table,
			"profile_transition_failed_table_verify_rolled_back_previous_retained_verified",
			code_out);
	}

	/* 4. Enable custom fan control last. */
	if (cand_entry_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_CUSTOM) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_CUSTOM) {
		return profile_entry_rollback(c, previous_table,
			"profile_transition_failed_custom_enable_rolled_back_previous_retained_verified",
			code_out);
	}

	/* 5. Fresh complete custom-active verification of the target profile. */
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ownership_class(own) != XMG_OWN_CLASS_ACTIVE ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &mode) < 0 ||
	    mode != XMG_CAND_MODE_CUSTOM ||
	    cand_read_reg(c, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    !xmg_cand_split_enabled_valid(split) ||
	    check_table_bytes(c, target_table) != 0) {
		return profile_entry_rollback(c, previous_table,
			"profile_transition_failed_final_verify_rolled_back_previous_retained_verified",
			code_out);
	}
	if ((c->writes_total - start_writes) != XMG_CAND_ENTRY_NORMAL_WRITES) {
		return profile_entry_rollback(c, previous_table,
			"profile_transition_failed_write_accounting_rolled_back_previous_retained_verified",
			code_out);
	}
	memcpy(c->expected_table, target_table, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	c->ownership = XMG_OWN_HELD;
	c->table_state = XMG_TABLE_CONFIGURED;
	c->lifecycle = XMG_LC_CUSTOM_ACTIVE;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_ARMED;
	c->operation_in_progress = false;
	*code_out = "profile_transition_retained_custom_active_verified";
	return 0;
}

static int fast_entry_rollback(struct xmg_cand *c, const char *fail_code,
			       const char **code_out)
{
	uint8_t cur = 0, target = 0, b = 0;
	bool read_error = false;
	int vr;

	/* Only called after ownership was verified active from this operation's
	 * masked activation. Never release unknown/foreign ownership. */
	vr = read_verify_owner(c, &cur, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		*code_out = "fast_reentry_failed_rollback_ownership_not_verified_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	if (cand_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_DISABLED) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_DISABLED ||
	    cand_split_disable(c, NULL) != 0) {
		terminal_failed_held(c);
		*code_out = "fast_reentry_failed_rollback_control_write_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	/* The table was never written by fast re-entry; it must still match exactly. */
	if (check_table_bytes(c, c->expected_table) != 0) {
		c->table_state = XMG_TABLE_UNKNOWN;
		terminal_failed_held(c);
		*code_out = "fast_reentry_failed_rollback_table_not_verified_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	vr = read_verify_owner(c, &cur, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		*code_out = "fast_reentry_failed_rollback_owner_recheck_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	target = (uint8_t)(cur & (uint8_t)~XMG_CAND_OWN_BIT);
	if (cand_write_reg(c, XMG_CAND_REG_OWNERSHIP, target) < 0) {
		terminal_ambiguous(c);
		*code_out = "fast_reentry_failed_rollback_release_write_ambiguous_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0) {
		terminal_ambiguous(c);
		*code_out = "fast_reentry_failed_rollback_release_readback_ambiguous_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	if (ownership_class(b) != XMG_OWN_CLASS_INACTIVE) {
		if (ownership_class(b) == XMG_OWN_CLASS_ACTIVE)
			terminal_failed_held(c);
		else
			terminal_ambiguous(c);
		*code_out = "fast_reentry_failed_rollback_release_not_verified_ref_retained";
		c->operation_in_progress = false;
		return 0;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->ownership = XMG_OWN_RELEASED;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_RELEASED_RETAINED;
	c->session_policy = XMG_POLICY_CLEANUP_REQUIRED;
	c->cleanup_marker_required = true;
	c->operation_in_progress = false;
	*code_out = fail_code ? fail_code : "fast_reentry_failed_rolled_back_retained_verified";
	return 0;
}

int xmg_cand_fast_reentry_retained(struct xmg_cand *c,
				   const struct xmg_cand_hw_ops *ops, void *ctx,
				   const uint8_t expected_table[XMG_CAND_TABLE_LEN],
				   const char **code_out)
{
	uint8_t own = 0, mode = 0, split = 0, ctrl = 0, support = 0, b = 0;
	uint8_t target = 0;
	unsigned long long start_writes;
	bool lock_held;
	int ret;

	if (!c || !ops || !ops->ecrr || !ops->ecrw || !expected_table || !code_out)
		return -1;
	*code_out = "fast_reentry_precondition_failed";
	if (!c->kernel_lock_held)
		return -1;
	lock_held = c->kernel_lock_held;
	if (c->operation_in_progress || is_terminal(c))
		return -1;
	if (xmg_known_profile_validate(expected_table) != 0 &&
	    (p2d_native_curve_validate(expected_table) != 0 ||
	     p2d_native_curve_endpoint_validate(expected_table) != 0)) {
		*code_out = "fast_reentry_refused_table_not_known_validated_profile";
		return -1;
	}
	if (ops->ecrr(ctx, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_MODE, &mode) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_CTRL, &ctrl) < 0 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SUPPORT, &support) < 0) {
		*code_out = "fast_reentry_refused_baseline_read_error";
		return -1;
	}
	if (ownership_class(own) != XMG_OWN_CLASS_INACTIVE) {
		*code_out = "fast_reentry_refused_ownership_not_inactive";
		return -1;
	}
	if (mode != XMG_CAND_MODE_DISABLED) {
		*code_out = "fast_reentry_refused_mode_not_disabled";
		return -1;
	}
	if (!xmg_cand_split_rest_valid(split)) {
		*code_out = "fast_reentry_refused_split_not_baseline";
		return -1;
	}
	if (ctrl != XMG_CAND_CTRL_BASELINE || support != XMG_CAND_SUPPORT_BASELINE) {
		*code_out = "fast_reentry_refused_control_baseline_mismatch";
		return -1;
	}
	for (unsigned int i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (ops->ecrr(ctx, (uint16_t)(XMG_CAND_TABLE_BASE + i), &b) < 0) {
			*code_out = "fast_reentry_refused_table_read_error";
			return -1;
		}
		if (b != expected_table[i]) {
			*code_out = "fast_reentry_refused_table_not_exact_expected";
			return -1;
		}
	}

	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->kernel_lock_held = lock_held;
	memcpy(c->expected_table, expected_table, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	c->known_other_bits = (uint8_t)(own & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_UNKNOWN;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->watchdog = XMG_WD_ARMED;
	c->lifecycle = XMG_LC_ENTRY_IN_PROGRESS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->operation_in_progress = true;
	start_writes = c->writes_total;

	/* 1. Masked ownership activation preserving firmware-managed other bits. */
	target = (uint8_t)((own & (uint8_t)~XMG_CAND_OWN_BIT) | XMG_CAND_OWN_BIT);
	ret = cand_entry_write_reg(c, XMG_CAND_REG_OWNERSHIP, target);
	if (ret < 0) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "fast_reentry_failed_ownership_write_terminal_ref_retained";
		return 0;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0 ||
	    ownership_class(b) != XMG_OWN_CLASS_ACTIVE) {
		terminal_ambiguous(c);
		c->operation_in_progress = false;
		*code_out = "fast_reentry_failed_ownership_readback_terminal_ref_retained";
		return 0;
	}
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->known_other_bits = (uint8_t)(b & (uint8_t)~XMG_CAND_OWN_BIT);
	c->ownership = XMG_OWN_HELD;

	/* 2. Bit-selectively enable split table mode (set bit7, preserve all
	 * other bits including bit3) with fresh readback. */
	if (cand_split_rmw(c, true, &b) != 0) {
		return fast_entry_rollback(c, "fast_reentry_failed_split_rolled_back_retained_verified",
					   code_out);
	}

	/* 3. Enable custom fan control last (0x07C6 0x00 -> 0x04). */
	if (cand_entry_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_CUSTOM) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_CUSTOM) {
		return fast_entry_rollback(c, "fast_reentry_failed_custom_enable_rolled_back_retained_verified",
					   code_out);
	}

	/* 4. Fresh complete custom-active verification; table unchanged. */
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ownership_class(own) != XMG_OWN_CLASS_ACTIVE ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &mode) < 0 ||
	    mode != XMG_CAND_MODE_CUSTOM ||
	    cand_read_reg(c, XMG_CAND_REG_SPLIT, &split) < 0 ||
	    !xmg_cand_split_enabled_valid(split) ||
	    check_table_bytes(c, c->expected_table) != 0) {
		return fast_entry_rollback(c, "fast_reentry_failed_final_verify_rolled_back_retained_verified",
					   code_out);
	}
	if ((c->writes_total - start_writes) != XMG_CAND_FAST_REENTRY_WRITES) {
		return fast_entry_rollback(c, "fast_reentry_failed_write_accounting_rolled_back_retained_verified",
					   code_out);
	}
	c->ownership = XMG_OWN_HELD;
	c->table_state = XMG_TABLE_CONFIGURED;
	c->lifecycle = XMG_LC_CUSTOM_ACTIVE;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_ARMED;
	c->operation_in_progress = false;
	*code_out = "fast_reentry_retained_custom_active_verified";
	return 0;
}

int xmg_cand_init_custom(struct xmg_cand *c,
			 const struct xmg_cand_hw_ops *ops, void *ctx,
			 uint8_t ownership_held_raw,
			 const uint8_t expected_table[XMG_CAND_TABLE_LEN])
{
	uint8_t own = 0, b = 0;
	bool nonzero = false;
	unsigned int i;
	(void)ownership_held_raw;
	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->ownership = XMG_OWN_UNKNOWN;
	c->table_state = XMG_TABLE_UNKNOWN;
	c->lifecycle = XMG_LC_TERMINAL_AMBIGUOUS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_DISARMED;
	if (!ops || !ops->ecrr || !ops->ecrw)
		return -1;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++)
		if (expected_table[i] != 0)
			nonzero = true;
	if (!nonzero)
		return -1;
	if (ops->ecrr(ctx, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ownership_class(own) != XMG_OWN_CLASS_ACTIVE ||
	    ops->ecrr(ctx, XMG_CAND_REG_MODE, &b) < 0 || b != 0x04 ||
	    ops->ecrr(ctx, XMG_CAND_REG_SPLIT, &b) < 0 ||
	    !xmg_cand_split_enabled_valid(b))
		return -1;
	memcpy(c->expected_table, expected_table, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	if (check_table_bytes(c, expected_table) != 0)
		return -1;
	c->ownership = XMG_OWN_HELD;
	c->table_state = XMG_TABLE_CONFIGURED;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->watchdog = XMG_WD_ARMED;
	c->lifecycle = XMG_LC_CUSTOM_ACTIVE;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->known_other_bits = (uint8_t)(own & (uint8_t)~XMG_CAND_OWN_BIT);
	c->kernel_lock_held = false;
	return 0;
}

int xmg_cand_init_cleanup(struct xmg_cand *c,
			  const struct xmg_cand_hw_ops *ops, void *ctx,
			  uint8_t ownership_released_raw,
			  const uint8_t expected_retained[XMG_CAND_TABLE_LEN])
{
	uint8_t own = 0, b = 0;
	bool nonzero = false;
	unsigned int i;
	(void)ownership_released_raw;
	memset(c, 0, sizeof(*c));
	c->ops = ops;
	c->ctx = ctx;
	c->ownership = XMG_OWN_UNKNOWN;
	c->table_state = XMG_TABLE_UNKNOWN;
	c->lifecycle = XMG_LC_TERMINAL_AMBIGUOUS;
	c->session_policy = XMG_POLICY_BLOCKED;
	c->watchdog = XMG_WD_DISARMED;
	if (!ops || !ops->ecrr || !ops->ecrw)
		return -1;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++)
		if (expected_retained[i] != 0)
			nonzero = true;
	if (!nonzero)
		return -1;
	if (ops->ecrr(ctx, XMG_CAND_REG_OWNERSHIP, &own) < 0 ||
	    ownership_class(own) != XMG_OWN_CLASS_INACTIVE ||
	    ops->ecrr(ctx, XMG_CAND_REG_MODE, &b) < 0 || b != XMG_CAND_MODE_DISABLED ||
	    ops->ecrr(ctx, XMG_CAND_REG_SPLIT, &b) < 0 ||
	    !xmg_cand_split_rest_valid(b))
		return -1;
	memcpy(c->expected_table, expected_retained, XMG_CAND_TABLE_LEN);
	c->have_expected_table = true;
	if (check_table_bytes(c, expected_retained) != 0)
		return -1;
	c->ownership = XMG_OWN_RELEASED;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_RELEASED_RETAINED;
	c->session_policy = XMG_POLICY_CLEANUP_REQUIRED;
	c->known_other_bits = (uint8_t)(own & (uint8_t)~XMG_CAND_OWN_BIT);
	c->cleanup_marker_required = true;
	c->kernel_lock_held = false;
	return 0;
}

int xmg_cand_restore_retained(struct xmg_cand *c, const char **code_out)
{
	bool read_error = false;
	int vr;
	uint8_t b, cur, target;

	c->call_writes_start = c->writes_total;
	*code_out = "precondition_failed";
	if (!c->kernel_lock_held)
		return -1;
	if (c->lifecycle != XMG_LC_CUSTOM_ACTIVE ||
	    c->ownership != XMG_OWN_HELD || c->watchdog != XMG_WD_ARMED ||
	    c->operation_in_progress)
		return -1;
	c->operation_in_progress = true;
	c->lifecycle = XMG_LC_NORMAL_RESTORE;

	vr = read_verify_owner(c, NULL, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		*code_out = "ownership_initial_not_verified";
		goto out;
	}
	/* 1. disable custom + readback */
	if (cand_write_reg(c, XMG_CAND_REG_MODE, XMG_CAND_MODE_DISABLED) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0 ||
	    b != XMG_CAND_MODE_DISABLED) {
		emergency_zero_fallback(c);
		*code_out = "fallback_zero_after_disable_failure";
		goto out;
	}
	/* 2. bit-selective split restore (clear bit7 only, preserve foreign bits) */
	if (cand_split_disable(c, NULL) != 0) {
		emergency_zero_fallback(c);
		*code_out = "fallback_zero_after_split_failure";
		goto out;
	}
	/* 3. fresh full table verification */
	if (!verify_table_bytes(c, c->expected_table)) {
		emergency_zero_fallback(c);
		*code_out = "fallback_zero_after_table_verify_failure";
		goto out;
	}
	/* 4. claim watchdog under operation lock */
	if (!cand_claim_watchdog(c)) {
		emergency_zero_fallback(c);
		*code_out = "fallback_zero_after_watchdog_claim_failure";
		goto out;
	}
	c->watchdog = XMG_WD_RELEASE_CLAIMED;
	/* 5. fresh ownership verify before explicit release write */
	vr = read_verify_owner(c, &cur, &read_error);
	if (vr != 0) {
		terminal_ambiguous(c);
		*code_out = read_error ? "ownership_prerelease_read_failed"
				       : "ownership_prerelease_not_verified";
		goto out;
	}
	target = (uint8_t)(cur & (uint8_t)~XMG_CAND_OWN_BIT);
	if (cand_write_reg(c, XMG_CAND_REG_OWNERSHIP, target) < 0) {
		terminal_ambiguous(c);
		*code_out = "ownership_release_ambiguous";
		goto out;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0) {
		terminal_ambiguous(c);
		*code_out = "ownership_release_ambiguous";
		goto out;
	}
	if (ownership_class(b) == XMG_OWN_CLASS_ACTIVE) {
		c->table_state = XMG_TABLE_PARTIAL;
		terminal_failed_held(c);
		*code_out = "ownership_release_not_effective";
		goto out;
	}
	if (ownership_class(b) != XMG_OWN_CLASS_INACTIVE) {
		terminal_ambiguous(c);
		*code_out = "ownership_release_ambiguous";
		goto out;
	}
	/* Firmware-managed bit2 may transition on readback; ownership is bit0. */
	if (((b ^ target) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->ownership = XMG_OWN_RELEASED;
	c->table_state = XMG_TABLE_RETAINED_NONZERO;
	c->cooling = XMG_COOL_UNVERIFIED;
	c->session_policy = XMG_POLICY_CLEANUP_REQUIRED;
	c->cleanup_marker_required = true;
	if (!cand_disarm_watchdog(c)) {
		c->lifecycle = XMG_LC_TERMINAL_AMBIGUOUS;
		c->session_policy = XMG_POLICY_BLOCKED;
		c->watchdog = XMG_WD_DISARMED;
		*code_out = "watchdog_disarm_unconfirmed";
		goto out;
	}
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_RELEASED_RETAINED;
	*code_out = "retained_release_verified";
out:
	c->operation_in_progress = false;
	return 0;
}

int xmg_cand_cleanup_retained(struct xmg_cand *c, bool explicit_auth,
			      const char **code_out)
{
	uint8_t own_before, b, target_own, target_release;
	unsigned int i;
	static const uint8_t zero_table[XMG_CAND_TABLE_LEN] = {0};

	c->call_writes_start = c->writes_total;
	*code_out = "precondition_failed";
	if (!explicit_auth) {
		*code_out = "cleanup_not_authorized";
		return -1;
	}
	if (!c->kernel_lock_held) {
		*code_out = "cleanup_operation_lock_unavailable";
		return -1;
	}
	if (is_terminal(c) ||
	    (c->lifecycle != XMG_LC_RELEASED_RETAINED &&
	     c->lifecycle != XMG_LC_UNLOAD_ELIGIBLE_RETAINED) ||
	    c->ownership != XMG_OWN_RELEASED ||
	    c->table_state != XMG_TABLE_RETAINED_NONZERO ||
	    c->watchdog != XMG_WD_DISARMED || c->operation_in_progress ||
	    !c->have_expected_table)
		return -1;
	c->operation_in_progress = true;
	c->watchdog = XMG_WD_RELEASE_CLAIMED;
	/* Fresh exact hardware recheck before any write. */
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &own_before) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_MODE, &b) < 0) {
		terminal_ambiguous(c);
		*code_out = "cleanup_precondition_ambiguous";
		goto out;
	}
	if (b != XMG_CAND_MODE_DISABLED) {
		terminal_ambiguous(c);
		*code_out = "cleanup_precondition_mismatch_no_write";
		goto out;
	}
	if (cand_read_reg(c, XMG_CAND_REG_SPLIT, &b) < 0) {
		terminal_ambiguous(c);
		*code_out = "cleanup_precondition_ambiguous";
		goto out;
	}
	if (!xmg_cand_split_rest_valid(b)) {
		terminal_ambiguous(c);
		*code_out = "cleanup_precondition_mismatch_no_write";
		goto out;
	}
	{
		int tr = check_table_bytes(c, c->expected_table);
		if (tr < 0) {
			terminal_ambiguous(c);
			*code_out = "cleanup_precondition_ambiguous";
			goto out;
		}
		if (tr > 0) {
			terminal_ambiguous(c);
			*code_out = "cleanup_precondition_mismatch_no_write";
			goto out;
		}
	}
	if (ownership_class(own_before) == XMG_OWN_CLASS_ACTIVE) {
		terminal_failed_held(c);
		*code_out = "cleanup_precondition_ownership_active";
		goto out;
	}
	if (ownership_class(own_before) != XMG_OWN_CLASS_INACTIVE) {
		terminal_ambiguous(c);
		*code_out = "cleanup_precondition_ownership_unexpected";
		goto out;
	}
	c->known_other_bits = (uint8_t)(own_before & (uint8_t)~XMG_CAND_OWN_BIT);
	target_own = (uint8_t)(own_before | XMG_CAND_OWN_BIT);
	c->lifecycle = XMG_LC_CLEANUP_REACQUIRE;
	/* Narrow reacquire write while cached ownership is released: only via
	 * special branch, same address/mask checked above. */
	if (!c->ops || !c->ops->ecrw) {
		terminal_ambiguous(c);
		*code_out = "cleanup_reacquire_ambiguous";
		goto out;
	}
	if (cand_write_reacquire(c, target_own) < 0 ||
	    cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0) {
		uint8_t safe = 0;
		if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &safe) == 0 &&
		    ownership_class(safe) == XMG_OWN_CLASS_ACTIVE)
			terminal_failed_held(c);
		else
			terminal_ambiguous(c);
		*code_out = "cleanup_reacquire_ambiguous";
		goto out;
	}
	if (ownership_class(b) != XMG_OWN_CLASS_ACTIVE) {
		terminal_ambiguous(c);
		*code_out = "cleanup_reacquire_mismatch";
		goto out;
	}
	if (((b ^ target_own) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->ownership = XMG_OWN_HELD;
	c->lifecycle = XMG_LC_CLEANUP_ZEROING;
	for (i = 0; i < XMG_CAND_TABLE_LEN; i++) {
		if (cand_write_reg(c, (uint16_t)(XMG_CAND_TABLE_BASE + i),
				   zero_table[i]) < 0) {
			c->table_state = XMG_TABLE_PARTIAL;
			terminal_failed_held(c);
			*code_out = "cleanup_zero_failed_held";
			goto out;
		}
	}
	if (!verify_table_bytes(c, zero_table)) {
		c->table_state = XMG_TABLE_PARTIAL;
		terminal_failed_held(c);
		*code_out = "cleanup_zero_failed_held";
		goto out;
	}
	c->table_state = XMG_TABLE_ORIGINAL_ZERO;
	c->cleanup_table_zero_verified = true;
	{
		uint8_t fresh_owner = 0;
		bool read_error = false;
		if (read_verify_owner(c, &fresh_owner, &read_error) != 0) {
			terminal_ambiguous(c);
			*code_out = "cleanup_release_ambiguous";
			goto out;
		}
		target_release = (uint8_t)(fresh_owner & (uint8_t)~XMG_CAND_OWN_BIT);
	}
	if (cand_write_reg(c, XMG_CAND_REG_OWNERSHIP, target_release) < 0) {
		terminal_ambiguous(c);
		*code_out = "cleanup_release_ambiguous";
		goto out;
	}
	if (cand_read_reg(c, XMG_CAND_REG_OWNERSHIP, &b) < 0) {
		terminal_ambiguous(c);
		*code_out = "cleanup_release_ambiguous";
		goto out;
	}
	if (ownership_class(b) == XMG_OWN_CLASS_ACTIVE) {
		terminal_failed_held(c);
		*code_out = "cleanup_release_mismatch";
		goto out;
	}
	if (ownership_class(b) != XMG_OWN_CLASS_INACTIVE) {
		terminal_ambiguous(c);
		*code_out = "cleanup_release_mismatch";
		goto out;
	}
	if (((b ^ target_release) & 0x04u) != 0)
		c->bit2_transition_observed = true;
	c->ownership = XMG_OWN_RELEASED;
	c->watchdog = XMG_WD_DISARMED;
	c->lifecycle = XMG_LC_CLEANED_RELEASED;
	c->session_policy = XMG_POLICY_NORMAL_ARM_ALLOWED;
	c->cleanup_marker_required = false;
	*code_out = "retained_cleanup_verified_zero_released";
out:
	c->operation_in_progress = false;
	return 0;
}

int xmg_cand_notify_watchdog_expired(struct xmg_cand *c,
				     const char **code_out)
{
	if (!c->operation_in_progress)
		c->call_writes_start = c->writes_total;
	if (is_terminal(c)) {
		*code_out = "no_action_terminal_state";
		return 0;
	}
	if (c->operation_in_progress) {
		*code_out = "expiry_deferred_operation_lock";
		return -1;
	}
	if (c->watchdog == XMG_WD_RELEASE_CLAIMED) {
		*code_out = "expiry_ignored_release_claimed";
		return -1;
	}
	if (c->ownership == XMG_OWN_HELD &&
	    (c->lifecycle == XMG_LC_CUSTOM_ACTIVE ||
	     c->lifecycle == XMG_LC_NORMAL_RESTORE)) {
		emergency_zero_fallback(c);
		if (c->lifecycle == XMG_LC_CLEANED_RELEASED &&
		    c->ownership == XMG_OWN_RELEASED &&
		    c->table_state == XMG_TABLE_ORIGINAL_ZERO) {
			*code_out = "watchdog_emergency_zero_completed";
			return 0;
		}
		*code_out = "watchdog_emergency_zero_failed";
		return 0;
	}
	if (c->ownership == XMG_OWN_RELEASED) {
		*code_out = "no_writes_after_release";
		return -1;
	}
	*code_out = "no_action";
	return -1;
}

void xmg_cand_notify_service_crash(struct xmg_cand *c)
{
	(void)c; /* crash itself never writes; kernel watchdog later decides */
}

int xmg_cand_record_immediate_cooling(struct xmg_cand *c, bool verified,
				      const char **code_out)
{
	if (c->lifecycle != XMG_LC_RELEASED_RETAINED ||
	    c->ownership != XMG_OWN_RELEASED || c->immediate_recorded ||
	    c->independent_recorded) {
		*code_out = "precondition_failed";
		return -1;
	}
	c->immediate_recorded = true;
	c->immediate_verified = verified;
	c->cooling = verified ? XMG_COOL_IMMEDIATE_VERIFIED
			      : XMG_COOL_IMMEDIATE_FAILED;
	*code_out = verified ? "immediate_cooling_verified"
			     : "immediate_cooling_failed";
	return 0;
}

int xmg_cand_record_independent_recovery(struct xmg_cand *c, bool verified,
                                         const char **code_out)
{
	/* Independent read-only recovery evidence may be recorded directly after
	 * restore (when no immediate observation was recorded) or after a failed
	 * immediate observation. It is refused once immediate cooling is already
	 * verified or a previous independent record exists. */
	if ((c->immediate_recorded && c->immediate_verified) ||
	    c->ownership != XMG_OWN_RELEASED || c->independent_recorded ||
	    (c->lifecycle != XMG_LC_RELEASED_RETAINED &&
	     c->lifecycle != XMG_LC_UNLOAD_ELIGIBLE_RETAINED)) {
		*code_out = "precondition_failed";
		return -1;
	}
	c->independent_recorded = true;
	c->independent_verified = verified;
	c->cooling = verified ? XMG_COOL_FOLLOWUP_VERIFIED
			      : XMG_COOL_FOLLOWUP_UNRESOLVED;
	*code_out = verified ? "independent_recovery_verified"
			     : "independent_recovery_unresolved";
	return 0;
}

int xmg_cand_disarm_unload(struct xmg_cand *c, bool retained_marker_ack,
			   const char **code_out)
{
	if (c->lifecycle != XMG_LC_RELEASED_RETAINED &&
	    c->lifecycle != XMG_LC_UNLOAD_ELIGIBLE_RETAINED) {
		*code_out = "precondition_failed";
		return -1;
	}
	if (c->ownership != XMG_OWN_RELEASED ||
	    c->table_state != XMG_TABLE_RETAINED_NONZERO ||
	    c->watchdog != XMG_WD_DISARMED || c->operation_in_progress) {
		*code_out = "precondition_failed";
		return -1;
	}
	if (!retained_marker_ack) {
		*code_out = "cleanup_not_authorized";
		return -1;
	}
	if ((!c->immediate_recorded && !c->independent_recorded) ||
	    (c->cooling == XMG_COOL_IMMEDIATE_FAILED && !c->independent_recorded) ||
	    c->cooling == XMG_COOL_FOLLOWUP_UNRESOLVED ||
	    (c->cooling != XMG_COOL_IMMEDIATE_VERIFIED &&
	     c->cooling != XMG_COOL_FOLLOWUP_VERIFIED)) {
		*code_out = "precondition_failed";
		return -1;
	}
	c->lifecycle = XMG_LC_UNLOAD_ELIGIBLE_RETAINED;
	c->cleanup_marker_required = true;
	c->session_policy = XMG_POLICY_CLEANUP_REQUIRED;
	*code_out = "module_unload_eligible_retained_table";
	return 0;
}

unsigned long long xmg_cand_call_writes(const struct xmg_cand *c)
{
	return (unsigned long long)(c->writes_total - c->call_writes_start);
}

const char *xmg_cand_state_name(enum xmg_cand_lifecycle lc)
{
	switch (lc) {
	case XMG_LC_CUSTOM_ACTIVE: return "custom_control_active";
	case XMG_LC_NORMAL_RESTORE: return "normal_retained_restore_in_progress";
	case XMG_LC_RELEASED_RETAINED: return "released_table_retained";
	case XMG_LC_UNLOAD_ELIGIBLE_RETAINED: return "module_unload_eligible_retained_table";
	case XMG_LC_CLEANUP_REACQUIRE: return "cleanup_ownership_reacquire";
	case XMG_LC_CLEANUP_ZEROING: return "cleanup_zeroing_table";
	case XMG_LC_CLEANED_RELEASED: return "cleanup_zero_table_released";
	case XMG_LC_TERMINAL_FAILED_HELD: return "terminal_failed_ownership_held";
	case XMG_LC_TERMINAL_AMBIGUOUS: return "terminal_ambiguous_no_writes";
	case XMG_LC_ENTRY_IN_PROGRESS: return "entry_in_progress";
	}
	return "unknown";
}
const char *xmg_cand_ownership_name(enum xmg_cand_ownership o)
{
	return o == XMG_OWN_RELEASED ? "released" :
	       o == XMG_OWN_HELD ? "held" : "unknown";
}
const char *xmg_cand_table_name(enum xmg_cand_table t)
{
	switch (t) {
	case XMG_TABLE_ORIGINAL_ZERO: return "original_zero_verified";
	case XMG_TABLE_CONFIGURED: return "configured_verified_nonzero";
	case XMG_TABLE_PARTIAL: return "partial_after_write_failure";
	case XMG_TABLE_RETAINED_NONZERO: return "retained_nonzero_verified";
	default: return "unknown";
	}
}
const char *xmg_cand_cooling_name(enum xmg_cand_cooling co)
{
	switch (co) {
	case XMG_COOL_UNVERIFIED: return "unverified_after_release";
	case XMG_COOL_IMMEDIATE_VERIFIED: return "immediate_automatic_verified";
	case XMG_COOL_IMMEDIATE_FAILED: return "immediate_automatic_failed";
	case XMG_COOL_FOLLOWUP_VERIFIED: return "independent_read_only_recovery_verified";
	case XMG_COOL_FOLLOWUP_UNRESOLVED: return "independent_read_only_recovery_unresolved";
	}
	return "unknown";
}
const char *xmg_cand_policy_name(enum xmg_cand_policy p)
{
	return p == XMG_POLICY_NORMAL_ARM_ALLOWED ? "normal_arm_allowed" :
	       p == XMG_POLICY_CLEANUP_REQUIRED ? "retained_table_cleanup_required" :
	       "blocked_terminal_or_unknown";
}
