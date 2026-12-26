/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/*
 * Retained-table recovery contract used by the productive xmg_fan_lifecycle
 * kernel module. All EC access goes through an injected callback boundary;
 * no ACPI/sysfs/EC code here.
 */
#ifndef XMG_RETAINED_CANDIDATE_H
#define XMG_RETAINED_CANDIDATE_H

#include <stdbool.h>
#include <stdint.h>

/* EC register map for the E24 reference firmware. A port needs a separate,
 * validated map, including ownership, readback, and firmware fallback. */
#define XMG_CAND_REG_OWNERSHIP 0x0741u
#define XMG_CAND_REG_MODE      0x07C6u
#define XMG_CAND_REG_SPLIT     0x07C5u
#define XMG_CAND_TABLE_BASE    0x0F00u
#define XMG_CAND_TABLE_LEN     96u
#define XMG_CAND_OWN_BIT       0x01u
#define XMG_CAND_MODE_DISABLED 0x00u
#define XMG_CAND_SPLIT_REST   0x20u
#define XMG_CAND_SPLIT_REST_BIT3 0x28u
#define XMG_CAND_SPLIT_ENABLED 0xa0u
#define XMG_CAND_SPLIT_ENABLED_BIT3 0xa8u
#define XMG_CAND_SPLIT_MODE_BIT 0x80u
#define XMG_CAND_SPLIT_FOREIGN_MASK 0x7fu

/* E24 split-register semantics:
 * firmware may set the otherwise-unassigned bit3 (0x08) across s2idle/EC
 * resume; it is preserved as a foreign bit, never cleared or overwritten.
 * Controlled bit7 enables split tables; bit5 (WHMS) is part of the observed
 * baseline. Only these exact allowlisted auto/active bytes are accepted. */
static inline bool xmg_cand_split_rest_valid(uint8_t v)
{
	return v == XMG_CAND_SPLIT_REST || v == XMG_CAND_SPLIT_REST_BIT3;
}

static inline bool xmg_cand_split_enabled_valid(uint8_t v)
{
	return v == XMG_CAND_SPLIT_ENABLED || v == XMG_CAND_SPLIT_ENABLED_BIT3;
}

static inline uint8_t xmg_cand_split_enable_rmw(uint8_t v)
{
	return (uint8_t)(v | XMG_CAND_SPLIT_MODE_BIT);
}

static inline uint8_t xmg_cand_split_disable_rmw(uint8_t v)
{
	return (uint8_t)(v & (uint8_t)~XMG_CAND_SPLIT_MODE_BIT);
}
#define XMG_CAND_MODE_CUSTOM  0x04u
#define XMG_CAND_REG_CTRL     0x0751u
#define XMG_CAND_REG_SUPPORT  0x078eu
#define XMG_CAND_CTRL_BASELINE    0x10u
#define XMG_CAND_SUPPORT_BASELINE 0xecu
#define XMG_CAND_ENTRY_NORMAL_WRITES 99u
#define XMG_CAND_FAST_REENTRY_WRITES 3u

enum xmg_cand_ownership {
	XMG_OWN_RELEASED = 0,
	XMG_OWN_HELD,
	XMG_OWN_UNKNOWN,
};

enum xmg_cand_table {
	XMG_TABLE_ORIGINAL_ZERO = 0,
	XMG_TABLE_CONFIGURED,
	XMG_TABLE_PARTIAL,
	XMG_TABLE_RETAINED_NONZERO,
	XMG_TABLE_UNKNOWN,
};

enum xmg_cand_cooling {
	XMG_COOL_UNVERIFIED = 0,
	XMG_COOL_IMMEDIATE_VERIFIED,
	XMG_COOL_IMMEDIATE_FAILED,
	XMG_COOL_FOLLOWUP_VERIFIED,
	XMG_COOL_FOLLOWUP_UNRESOLVED,
};

enum xmg_cand_watchdog {
	XMG_WD_ARMED = 0,
	XMG_WD_RELEASE_CLAIMED,
	XMG_WD_DISARMED,
};

enum xmg_cand_lifecycle {
	XMG_LC_CUSTOM_ACTIVE = 0,
	XMG_LC_NORMAL_RESTORE,
	XMG_LC_RELEASED_RETAINED,
	XMG_LC_UNLOAD_ELIGIBLE_RETAINED,
	XMG_LC_CLEANUP_REACQUIRE,
	XMG_LC_CLEANUP_ZEROING,
	XMG_LC_CLEANED_RELEASED,
	XMG_LC_TERMINAL_FAILED_HELD,
	XMG_LC_TERMINAL_AMBIGUOUS,
	XMG_LC_ENTRY_IN_PROGRESS,
};

enum xmg_cand_policy {
	XMG_POLICY_BLOCKED = 0,
	XMG_POLICY_CLEANUP_REQUIRED,
	XMG_POLICY_NORMAL_ARM_ALLOWED,
};

struct xmg_cand_hw_ops {
	/* Return 0 on success, negative errno-like value on read/write error. */
	int (*ecrr)(void *ctx, uint16_t addr, uint8_t *out);
	int (*ecrw)(void *ctx, uint16_t addr, uint8_t value);
	/* Optional kernel watchdog claim/disarm hooks; NULL means success. */
	bool (*claim_watchdog_for_release)(void *ctx);
	bool (*disarm_watchdog_after_release)(void *ctx);
};

struct xmg_cand {
	const struct xmg_cand_hw_ops *ops;
	void *ctx;
	enum xmg_cand_ownership ownership;
	enum xmg_cand_table table_state;
	enum xmg_cand_cooling cooling;
	enum xmg_cand_watchdog watchdog;
	enum xmg_cand_lifecycle lifecycle;
	enum xmg_cand_policy session_policy;
	bool kernel_lock_held;       /* set only by wrapper holding mutex */
	bool operation_in_progress;  /* set by candidate for whole transaction */
	bool immediate_recorded;
	bool immediate_verified;
	bool independent_recorded;
	bool independent_verified;
	bool cleanup_marker_required;
	bool cleanup_table_zero_verified;
	bool bit2_transition_observed;
	bool have_expected_table;
	uint8_t expected_table[XMG_CAND_TABLE_LEN];
	uint8_t known_other_bits;
	uint64_t writes_total;
	uint64_t call_writes_start;
};

int xmg_cand_init_custom(struct xmg_cand *c,
			 const struct xmg_cand_hw_ops *ops, void *ctx,
			 uint8_t ownership_held_raw,
			 const uint8_t expected_table[XMG_CAND_TABLE_LEN]);
int xmg_cand_init_cleanup(struct xmg_cand *c,
			  const struct xmg_cand_hw_ops *ops, void *ctx,
			  uint8_t ownership_released_raw,
			  const uint8_t expected_retained[XMG_CAND_TABLE_LEN]);

/* Controlled entry from the verified automatic firmware baseline into the
 * custom-active hardware state required by xmg_cand_init_custom. Mirrors the
 * physically verified P2a native-table activation sequence:
 *   baseline checks (ownership inactive, mode0, split0x20, ctrl0x10,
 *   support0xEC, table all-zero) -> masked ownership activate -> split0xA0 ->
 *   96-byte validated native table in verified write order -> mode0x04 ->
 *   fresh full readback verification. Any failure after the ownership write
 *   attempts the bounded zero-table/ownership-release fallback and leaves a
 *   fail-closed code. Requires c->kernel_lock_held=true (controller mutex)
 *   and a live kernel watchdog/ref held by the controller. Returns 0 when the
 *   entry attempt executed (success CUSTOM_ACTIVE or fail-closed), <0 on
 *   precondition refusal before any write. */
int xmg_cand_enter_custom_active(struct xmg_cand *c,
				 const struct xmg_cand_hw_ops *ops, void *ctx,
				 const uint8_t expected_table[XMG_CAND_TABLE_LEN],
				 const char **code_out);

/* Fast re-entry from a freshly verified automatic retained state with the
 * exact bound expected_table already present at 0x0F00..0x0F5F.  Performs
 * exactly three EC writes: masked ownership activation (preserving other
 * bits), split 0xA0, custom mode 0x04. No table write is issued. On failure
 * after ownership was verified acquired by this operation, bounded rollback
 * disables custom, restores split 0x20, verifies the table unchanged and
 * releases ownership last; unverified/foreign ownership is never released. */
int xmg_cand_fast_reentry_retained(struct xmg_cand *c,
				   const struct xmg_cand_hw_ops *ops, void *ctx,
				   const uint8_t expected_table[XMG_CAND_TABLE_LEN],
				   const char **code_out);

/* Controlled profile transition from a freshly verified automatic retained
 * state holding exact known previous_table to a different exact known target
 * profile.  Performs the same 99-write entry sequence as full entry (masked
 * ownership activation, split0xA0, complete 96-byte target table in verified
 * order, mode0x04). On failure after ownership is held, bounded rollback
 * restores the exact previous retained table, verifies it and releases only
 * ownership freshly verified by this operation; no zero-table cleanup and no
 * foreign/unknown ownership release. Requires c->kernel_lock_held=true and a
 * live kernel watchdog/ref held by controller. */
int xmg_cand_enter_custom_active_from_retained(struct xmg_cand *c,
	const struct xmg_cand_hw_ops *ops, void *ctx,
	const uint8_t previous_table[XMG_CAND_TABLE_LEN],
	const uint8_t target_table[XMG_CAND_TABLE_LEN],
	const char **code_out);

/* Return 0 when function executed (even fail-closed terminal), negative on
 * precondition/lock refusal. code_out points to static result string. */
int xmg_cand_restore_retained(struct xmg_cand *c, const char **code_out);
int xmg_cand_cleanup_retained(struct xmg_cand *c, bool explicit_auth,
			      const char **code_out);
int xmg_cand_notify_watchdog_expired(struct xmg_cand *c,
				     const char **code_out);
void xmg_cand_notify_service_crash(struct xmg_cand *c);
int xmg_cand_record_immediate_cooling(struct xmg_cand *c, bool verified,
				      const char **code_out);
int xmg_cand_record_independent_recovery(struct xmg_cand *c, bool verified,
                                         const char **code_out);
int xmg_cand_disarm_unload(struct xmg_cand *c, bool retained_marker_ack,
			   const char **code_out);

const char *xmg_cand_state_name(enum xmg_cand_lifecycle lc);
const char *xmg_cand_ownership_name(enum xmg_cand_ownership o);
const char *xmg_cand_table_name(enum xmg_cand_table t);
const char *xmg_cand_cooling_name(enum xmg_cand_cooling co);
const char *xmg_cand_policy_name(enum xmg_cand_policy p);
unsigned long long xmg_cand_call_writes(const struct xmg_cand *c);

#endif
