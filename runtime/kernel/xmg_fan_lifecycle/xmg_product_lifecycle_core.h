/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/*
 * Productive XMG FUSION E24 fan lifecycle core.
 *
 * Host-testable state machine for a long-running service-managed native
 * EC fan-profile session.  It is deliberately separate from the bounded
 * 120 s research controller and the protected zero-table recovery bundle.
 * All EC/kernel operations are injected through xlp_ops; no kernel headers
 * or OS calls are present here.
 *
 * Invariants:
 *  - init/load never touches the EC (no reads/writes, no watchdog, no ref).
 *  - Activating custom control always arms an independent kernel watchdog
 *    lease and holds a module reference before the first EC write.
 *  - Heartbeats renew only an unexpired, authenticated, freshly hardware-
 *    verified active session; a stale/expired lease cannot be renewed.
 *  - Normal service stop restores automatic control retaining the active
 *    96-byte table (3 writes) and releases the module reference only after
 *    fresh readback verification and outside-mutex cancel completion.
 *  - Lease expiry without heartbeat triggers the same restore_fallback with
 *    no userspace participation.  Faults keep the module reference and
 *    require an explicit verified recovery command; no blind release.
 */
#ifndef XMG_PRODUCT_LIFECYCLE_CORE_H
#define XMG_PRODUCT_LIFECYCLE_CORE_H

#include <stdbool.h>
#include <stdint.h>
#include "../xmg_recovery_candidate/xmg_retained_candidate.h"

#define XLP_LEASE_MIN_MS 5000u
#define XLP_LEASE_MAX_MS 30000u
#define XLP_LEASE_DEFAULT_MS 15000u
#define XLP_PROFILE_MAX 64u
/* Bounded non-blocking resume verification: initial check plus retries for
 * transient EC read unavailability; never blocks the PM notifier. */
#define XLP_RESUME_CHECK_INTERVAL_MS 250u
#define XLP_RESUME_CHECK_MAX 6u
#define XLP_RESUME_CHECK_BUDGET_MS 2000u
/* Firmware may set the otherwise-unassigned bit 3 of 0x07C5 (0x08)
 * across s2idle/EC resume. E24-specific qualification preserves it as a
 * foreign bit via bit-selective bit7 RMW and accepts only {0x20,0x28} in
 * automatic state and {0xA0,0xA8} in custom-active state. */
#define XLP_SPLIT_OBSERVED_ANOMALY 0x28u

enum xlp_state {
	XLP_STATE_LOADED_AUTOMATIC = 0,
	XLP_STATE_ACTIVE,
	XLP_STATE_RESTORED_AUTOMATIC,
	XLP_STATE_FAULT_SAFE,
	XLP_STATE_AUTOMATIC_OBSERVED_SPLIT_ANOMALY_ACTIVATION_BLOCKED,
};

enum xlp_entry_kind {
	XLP_ENTRY_NONE = 0,
	XLP_ENTRY_FAST_REENTRY_3W,
	XLP_ENTRY_PROFILE_TRANSITION_99W,
	XLP_ENTRY_ZERO_TABLE_ENTRY_99W,
};

/* Explicitly distinguish a userspace-requested early suspend preparation
 * from an actually entered kernel PM transition. Cancellation is only valid
 * in USERSPACE_PREPARED and never while KERNEL_PM_ACTIVE/resume verification. */
enum xlp_pm_phase {
	XLP_PM_PHASE_NONE = 0,
	XLP_PM_PHASE_USERSPACE_PREPARED,
	XLP_PM_PHASE_KERNEL_PM_ACTIVE,
};

struct xlp_ops {
	int (*ecrr)(void *ctx, uint16_t addr, uint8_t *out);
	int (*ecrw)(void *ctx, uint16_t addr, uint8_t value);
	int (*watchdog_arm)(void *ctx, unsigned int timeout_ms);
	bool (*module_get)(void *ctx);
	void (*module_put)(void *ctx);
	uint64_t (*monotonic_ms)(void *ctx);
	/* Optional bounded delay for native Fan Boost status-lag polling.
	 * Host tests may leave NULL (no sleep) or implement a simulated delay. */
	void (*sleep_us)(void *ctx, unsigned int usec);
};

struct xlp_telemetry {
	bool valid;
	uint8_t ec_temp_raw;
	uint8_t ec_gpu_candidate_raw;
	uint8_t pwm_primary;
	uint8_t pwm_secondary;
	unsigned int rpm_primary;
	unsigned int rpm_secondary;
};

struct xlp_boost_status {
	bool valid;
	bool control_bit6;
	bool status_bit2;
	bool consistent;
	bool trigger_bit2;
	uint8_t control_raw;
	uint8_t status_raw;
	uint8_t trigger_raw;
};

struct xlp {
	const struct xlp_ops *ops;
	void *ctx;
	const struct xmg_cand_hw_ops *sm_ops;
	struct xmg_cand cand;
	bool cand_initialized;
	enum xlp_state state;
	enum xlp_entry_kind entry_kind;
	bool session_active;
	bool lease_armed;
	bool watchdog_claimed;
	bool module_ref_held;
	bool hardware_auto_verified;
	bool fault_requires_review;
	bool post_cancel_required;
	bool release_ref_after_cancel;
	bool release_ref_pending;
	bool explicit_recovery_authorized;
	bool power_transition_prepared;
	enum xlp_pm_phase pm_phase;
	bool pm_pre_suspend_clean_idle;
	bool pm_pre_suspend_restore_verified;
	bool pm_pre_suspend_idle_release_verified;
	bool resume_pending;
	bool sm_disarm_callback_seen;
	char token[65];
	unsigned int lease_timeout_ms;
	uint64_t lease_deadline_ms;
	uint64_t session_started_ms;
	uint64_t last_restore_ms;
	unsigned long long heartbeat_seq;
	unsigned long long heartbeat_accepts;
	unsigned long long heartbeat_rejects;
	unsigned long long lease_expiry_calls;
	unsigned long long stale_callbacks;
	unsigned long long restore_successes;
	unsigned long long restore_failures;
	unsigned long long kernel_ecrr_calls;
	unsigned long long kernel_ecrw_attempts;
	unsigned long long kernel_ecrw_successes;
	unsigned long long total_ecrw_writes;
	unsigned int monitor_thermal_warn_streak;
	unsigned int monitor_stall_streak;
	unsigned int monitor_pwm_zero_streak;
	unsigned long long monitor_hazard_events;
	uint64_t resume_started_ms;
	uint64_t resume_budget_ms;
	uint64_t resume_interval_ms;
	unsigned int resume_checks_attempted;
	unsigned int resume_checks_max;
	uint64_t pm_transition_generation;
	bool pm_last_from_custom;
	char pm_last_custom_profile[XLP_PROFILE_MAX];
	char last_hazard[96];
	char active_profile[XLP_PROFILE_MAX];
	char retained_profile[XLP_PROFILE_MAX];
	char fault_reason[96];
	char last_code[128];
};

void xlp_init(struct xlp *c, const struct xlp_ops *ops, void *ctx);
int xlp_command(struct xlp *c, const char *cmd, const char *arg,
		const char **code_out);
void xlp_watchdog_expired(struct xlp *c, const char **code_out);
void xlp_finish_cancel(struct xlp *c, const char **code_out);
bool xlp_prepare_userspace_power_transition(struct xlp *c, const char **code_out);
bool xlp_prepare_power_transition(struct xlp *c, const char **code_out);
bool xlp_cancel_userspace_power_transition(struct xlp *c, const char **code_out);
bool xlp_complete_power_transition(struct xlp *c, const char **code_out);
int xlp_resume_check_step(struct xlp *c, const char **code_out);
int xlp_read_telemetry(struct xlp *c, struct xlp_telemetry *t);
int xlp_read_boost_status(struct xlp *c, struct xlp_boost_status *b);
const char *xlp_state_name(enum xlp_state s);
const char *xlp_entry_kind_name(enum xlp_entry_kind k);
const char *xlp_pm_phase_name(enum xlp_pm_phase p);

#endif /* XMG_PRODUCT_LIFECYCLE_CORE_H */
