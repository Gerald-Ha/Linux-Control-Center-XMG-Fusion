/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/*
 * Pure helpers for the P2d bounded multi-level custom fan-table experiment
 * and subsequent independent CPU/GPU control test.
 *
 * Uses the successfully verified P2c split-table universal layout unchanged:
 *   CPU end/upper 0x0F00..0x0F0F = 115,117..131
 *   CPU start/lower 0x0F10..0x0F1F = 0,116..130
 *   GPU end/upper 0x0F30..0x0F3F = 120,117..131 (TUXEDO GPU row0 quirk)
 *   GPU start/lower 0x0F40..0x0F4F = 0,116..130
 *   dummy rows 1..15 CPU/GPU duty = 200 (maximum cooling fallback)
 * Only row0 duty (CPU 0x0F20, GPU 0x0F50) varies with the requested
 * conservative percentage. Raw EC duty = 2 * percent (120..200).
 */
#ifndef XMG_P2D_FAN_TABLE_STATE_H
#define XMG_P2D_FAN_TABLE_STATE_H

#include "p2c_fan_table_state.h"

#define P2D_FAN_MIN_PCT 60u
#define P2D_FAN_MAX_PCT 100u
#define P2D_FAN_STEP_PCT 10u

static inline bool p2d_fan_pct_valid(u8 pct)
{
	if (pct < P2D_FAN_MIN_PCT || pct > P2D_FAN_MAX_PCT)
		return false;
	return (pct % P2D_FAN_STEP_PCT) == 0u;
}

/* Build the exact verified layout with requested row0 CPU/GPU duty. */
static inline int p2d_fan_table_build(u8 cpu_pct, u8 gpu_pct,
				      u8 out[P2C_FAN_TABLE_LEN])
{
	unsigned int i;

	if (!out || !p2d_fan_pct_valid(cpu_pct) || !p2d_fan_pct_valid(gpu_pct))
		return -ERANGE;
	for (i = 0; i < P2C_FAN_TABLE_LEN; i++)
		out[i] = p2c_fan_table_target[i];
	out[P2C_FAN_CPU_DUTY_OFF] = (u8)(2u * cpu_pct);
	out[P2C_FAN_GPU_DUTY_OFF] = (u8)(2u * gpu_pct);
	return 0;
}

/* Validate the exact known-working layout, dummy rows and row0 duties. */
static inline int p2d_fan_table_validate(const u8 *table)
{
	unsigned int i;

	if (!table)
		return -EINVAL;
	for (i = 0; i < P2C_FAN_TABLE_LEN; i++) {
		u8 expected = p2c_fan_table_target[i];
		if (i == P2C_FAN_CPU_DUTY_OFF || i == P2C_FAN_GPU_DUTY_OFF)
			continue;
		if (table[i] != expected)
			return -ERANGE;
	}
	for (i = 0; i < 2; i++) {
		u8 duty = i == 0 ? table[P2C_FAN_CPU_DUTY_OFF] :
				   table[P2C_FAN_GPU_DUTY_OFF];
		if ((duty % 20u) != 0u || duty < 2u * P2D_FAN_MIN_PCT ||
		    duty > 2u * P2D_FAN_MAX_PCT)
			return -ERANGE;
	}
	return 0;
}

static inline bool p2d_fan_table_is_target(const u8 *table, u8 cpu_pct,
					   u8 gpu_pct)
{
	u8 expected[P2C_FAN_TABLE_LEN];

	if (p2d_fan_table_build(cpu_pct, gpu_pct, expected) != 0)
		return false;
	for (unsigned int i = 0; i < P2C_FAN_TABLE_LEN; i++) {
		if (table[i] != expected[i])
			return false;
	}
	return true;
}

/*
 * P2d-4 in-place CPU fan-block update (validated against the archived
 * original XMG Control Center trace, not against TUXEDO's single-byte
 * direct-PWM path). XMG's observed selected-fan SET_FAN_SPEED_CURVE_SETTING
 * sequence writes exactly 47 table bytes while custom control remains
 * enabled (0x07C6 bit2 set): for row i=0..14 UpT[i], DownT[i+1], Duty[i];
 * then UpT[15], Duty[15]. Row-0 DownT (0x0F10 CPU) is never written.
 *
 * Authorized controlled in-place stages:
 *   P2d-4 increase CPU duty 60% -> 80% with GPU fixed at 80%;
 *   P2d-5 reduction CPU duty 80% -> 60% with GPU fixed at 80%.
 * Only these two exact edges are accepted while custom control stays enabled.
 */
#define P2D_INPLACE_CPU_BLOCK_LEN	47u
#define P2D_INPLACE_CPU_OLD_PCT		60u
#define P2D_INPLACE_GPU_OLD_PCT		80u
#define P2D_INPLACE_CPU_NEW_PCT		80u
#define P2D_INPLACE_GPU_NEW_PCT		80u
#define P2D_INPLACE_REDUCE_CPU_OLD_PCT	80u
#define P2D_INPLACE_REDUCE_GPU_OLD_PCT	80u
#define P2D_INPLACE_REDUCE_CPU_NEW_PCT	60u
#define P2D_INPLACE_REDUCE_GPU_NEW_PCT	80u

static const u8 p2d_inplace_cpu_block_offsets[P2D_INPLACE_CPU_BLOCK_LEN] = {
	/* i=0..14: UpT[i], DownT[i+1], Duty[i] interleaved per row */
	0x00, 0x11, 0x20,
	0x01, 0x12, 0x21,
	0x02, 0x13, 0x22,
	0x03, 0x14, 0x23,
	0x04, 0x15, 0x24,
	0x05, 0x16, 0x25,
	0x06, 0x17, 0x26,
	0x07, 0x18, 0x27,
	0x08, 0x19, 0x28,
	0x09, 0x1a, 0x29,
	0x0a, 0x1b, 0x2a,
	0x0b, 0x1c, 0x2b,
	0x0c, 0x1d, 0x2c,
	0x0d, 0x1e, 0x2d,
	0x0e, 0x1f, 0x2e,
	/* final row: UpT[15], Duty[15]; DownT row0 0x0F10 skipped */
	0x0f, 0x2f,
};

static inline bool p2d_fan_inplace_transition_allowed(u8 old_cpu_pct,
						      u8 old_gpu_pct,
						      u8 new_cpu_pct,
						      u8 new_gpu_pct)
{
	bool increase = old_cpu_pct == P2D_INPLACE_CPU_OLD_PCT &&
			old_gpu_pct == P2D_INPLACE_GPU_OLD_PCT &&
			new_cpu_pct == P2D_INPLACE_CPU_NEW_PCT &&
			new_gpu_pct == P2D_INPLACE_GPU_NEW_PCT;
	bool reduction = old_cpu_pct == P2D_INPLACE_REDUCE_CPU_OLD_PCT &&
			 old_gpu_pct == P2D_INPLACE_REDUCE_GPU_OLD_PCT &&
			 new_cpu_pct == P2D_INPLACE_REDUCE_CPU_NEW_PCT &&
			 new_gpu_pct == P2D_INPLACE_REDUCE_GPU_NEW_PCT;

	return increase || reduction;
}

static inline bool p2d_fan_inplace_is_reduction(u8 old_cpu_pct,
						u8 old_gpu_pct,
						u8 new_cpu_pct,
						u8 new_gpu_pct)
{
	return old_cpu_pct == P2D_INPLACE_REDUCE_CPU_OLD_PCT &&
	       old_gpu_pct == P2D_INPLACE_REDUCE_GPU_OLD_PCT &&
	       new_cpu_pct == P2D_INPLACE_REDUCE_CPU_NEW_PCT &&
	       new_gpu_pct == P2D_INPLACE_REDUCE_GPU_NEW_PCT;
}

/* True only when old->new changes exclusively the CPU row-0 duty byte. */
static inline bool p2d_fan_inplace_only_cpu_duty_changed(const u8 *before,
							 const u8 *after)
{
	unsigned int i;

	if (!before || !after)
		return false;
	for (i = 0; i < P2C_FAN_TABLE_LEN; i++) {
		if (i == P2C_FAN_CPU_DUTY_OFF)
			continue;
		if (before[i] != after[i])
			return false;
	}
	return before[P2C_FAN_CPU_DUTY_OFF] != after[P2C_FAN_CPU_DUTY_OFF];
}


/*
 * P2d-6 native XMG temperature-dependent table validation.
 *
 * Two layouts are accepted, each validated channel-by-channel fail-closed:
 * 1. legacy direct-row layout (conservative_v1/v2 archived physical tables):
 *    active rows start at row0 UpT=0/DownT=0, UpT/DownT/Duty nondecreasing,
 *    DownT<=UpT, duties 80..100%, sentinel rows 255/255/100%.
 * 2. XMG transition layout (vendor JSON translation observed from the
 *    original Windows service, diagnostic_xmg_v1):
 *    EC UpT[0..14]=JSON UpT[1..15], EC UpT[15]=255;
 *    EC DownT[1..15]=JSON DownT[0..14], EC DownT[0]=0 skipped;
 *    EC Duty[0..15]=2*JSON Duty[0..15].
 *    Row0 DownT is the exit threshold for row1; row i UpT enters row i.
 *    Requires positive hysteresis (exit<=entry), active duties 80..100%,
 *    at least one active duty<100%, and mandatory 100% sentinel fallback rows.
 *
 * This is a write-time safety envelope, not a firmware hysteresis claim.
 */
#define P2D_NATIVE_CURVE_ROWS		16u
#define P2D_NATIVE_MIN_DUTY_PCT		25u
#define P2D_NATIVE_MAX_DUTY_PCT		100u
#define P2D_NATIVE_MAX_ACTIVE_TEMP_C	100u
#define P2D_NATIVE_SENTINEL		255u

static inline int p2d_native_curve_validate_legacy_channel(const u8 *table,
							   unsigned int base)
{
	unsigned int i, active = 0;
	bool sentinel_seen = false, saw_lower_duty = false;
	unsigned int prev_up = 0, prev_down = 0, prev_duty = 0;

	if (!table)
		return -EINVAL;
	for (i = 0; i < P2D_NATIVE_CURVE_ROWS; i++) {
		u8 up = table[base + i];
		u8 down = table[base + 0x10u + i];
		u8 duty = table[base + 0x20u + i];
		unsigned int pct;

		if (up == P2D_NATIVE_SENTINEL) {
			sentinel_seen = true;
			if (down != P2D_NATIVE_SENTINEL ||
			    duty != 2u * P2D_NATIVE_MAX_DUTY_PCT)
				return -ERANGE;
			continue;
		}
		if (sentinel_seen || down == P2D_NATIVE_SENTINEL)
			return -ERANGE;
		if ((duty & 1u) != 0u)
			return -ERANGE;
		pct = duty / 2u;
		if (pct < P2D_NATIVE_MIN_DUTY_PCT ||
		    pct > P2D_NATIVE_MAX_DUTY_PCT)
			return -ERANGE;
		if (up > P2D_NATIVE_MAX_ACTIVE_TEMP_C ||
		    down > P2D_NATIVE_MAX_ACTIVE_TEMP_C)
			return -ERANGE;
		if (down > up)
			return -ERANGE;
		if (i == 0) {
			if (up != 0u || down != 0u)
				return -ERANGE;
		} else if (active > 0) {
			if (up <= prev_up || down < prev_down || duty < prev_duty)
				return -ERANGE;
		}
		if (pct < P2D_NATIVE_MAX_DUTY_PCT)
			saw_lower_duty = true;
		prev_up = up;
		prev_down = down;
		prev_duty = duty;
		active++;
	}
	if (active < 2u || !saw_lower_duty ||
	    prev_duty != 2u * P2D_NATIVE_MAX_DUTY_PCT)
		return -ERANGE;
	return 0;
}

static inline int p2d_native_curve_validate_xmg_channel(const u8 *table,
							unsigned int base)
{
	const u8 *up = table ? table + base : NULL;
	const u8 *down = table ? table + base + 0x10u : NULL;
	const u8 *duty = table ? table + base + 0x20u : NULL;
	unsigned int i, active_last = 0, prev_pct = 0;
	bool saw_lower_duty = false;

	if (!table)
		return -EINVAL;
	if (down[0] != 0u || up[15] != P2D_NATIVE_SENTINEL)
		return -ERANGE;
	/* Active rows are row0 plus rows 1..k where EC UpT[i-1] != 255. */
	for (i = 1u; i < P2D_NATIVE_CURVE_ROWS; i++) {
		if (up[i - 1u] == P2D_NATIVE_SENTINEL)
			break;
		active_last = i;
	}
	if (active_last < 1u || active_last >= P2D_NATIVE_CURVE_ROWS - 1u)
		return -ERANGE;
	/* Sentinel UpT tail starts at index active_last and extends through 15. */
	for (i = active_last; i < P2D_NATIVE_CURVE_ROWS; i++) {
		if (up[i] != P2D_NATIVE_SENTINEL)
			return -ERANGE;
	}
	/* EC UpT[0..active_last-1] are rising entry thresholds row1..k. */
	for (i = 0u; i < active_last; i++) {
		unsigned int entry = up[i];

		if (entry == 0u || entry > P2D_NATIVE_MAX_ACTIVE_TEMP_C)
			return -ERANGE;
		if (i > 0u && entry <= up[i - 1u])
			return -ERANGE;
	}
	/* EC DownT[1..active_last] are active exit thresholds for row1..k;
	 * EC DownT[active_last+1..15] must be 255 sentinel. */
	for (i = 1u; i <= active_last; i++) {
		unsigned int exit_t = down[i];
		unsigned int entry = up[i - 1u];

		if (exit_t == P2D_NATIVE_SENTINEL ||
		    exit_t > P2D_NATIVE_MAX_ACTIVE_TEMP_C || exit_t > entry)
			return -ERANGE;
	}
	for (i = active_last + 1u; i < P2D_NATIVE_CURVE_ROWS; i++) {
		if (down[i] != P2D_NATIVE_SENTINEL)
			return -ERANGE;
	}
	/* Duties: even raw=2*pct in 25..100, active nondecreasing row0..k,
	 * at least one below100%, all sentinel rows exactly100%. */
	for (i = 0u; i < P2D_NATIVE_CURVE_ROWS; i++) {
		unsigned int pct;

		if ((duty[i] & 1u) != 0u)
			return -ERANGE;
		pct = duty[i] / 2u;
		if (pct < P2D_NATIVE_MIN_DUTY_PCT ||
		    pct > P2D_NATIVE_MAX_DUTY_PCT)
			return -ERANGE;
		if (i <= active_last) {
			if (i > 0u && pct < prev_pct)
				return -ERANGE;
			prev_pct = pct;
			if (pct < P2D_NATIVE_MAX_DUTY_PCT)
				saw_lower_duty = true;
		} else if (pct != P2D_NATIVE_MAX_DUTY_PCT) {
			return -ERANGE;
		}
	}
	if (!saw_lower_duty)
		return -ERANGE;
	return 0;
}

#define P2D_CUSTOM_ANCHOR_DUTY_PCT	25u
#define P2D_CUSTOM_END_DUTY_PCT		100u
#define P2D_CUSTOM_MIN_POINT_GAP_C	2u
#define P2D_CUSTOM_CPU_END_MAX_TEMP_C	90u
#define P2D_CUSTOM_GPU_END_MAX_TEMP_C	85u

/* Mandatory endpoint validation for user LCC custom curves (custom_lcc_*).
 * Known physically qualified profiles remain governed by the exact known
 * profile whitelist; this function rejects every other native table whose
 * last active point is not 100% or whose endpoint exceeds the per-channel
 * maximum (CPU 90 C, GPU 85 C). */
static inline int p2d_native_curve_endpoint_validate_channel(const u8 *table,
							      unsigned int base,
							      unsigned int max_end_temp)
{
	const u8 *up, *duty;
	unsigned int i, active_last = 0;

	if (!table)
		return -EINVAL;
	if (p2d_native_curve_validate_xmg_channel(table, base) != 0)
		return -ERANGE;
	up = table + base;
	duty = table + base + 0x20u;
	for (i = 1u; i < P2D_NATIVE_CURVE_ROWS; i++) {
		if (up[i - 1u] == P2D_NATIVE_SENTINEL)
			break;
		active_last = i;
	}
	if (active_last < 1u || active_last >= P2D_NATIVE_CURVE_ROWS - 1u)
		return -ERANGE;
	if (duty[0] != 2u * P2D_CUSTOM_ANCHOR_DUTY_PCT)
		return -ERANGE;
	if (duty[active_last] != 2u * P2D_CUSTOM_END_DUTY_PCT)
		return -ERANGE;
	if (up[active_last - 1u] > max_end_temp)
		return -ERANGE;
	for (i = 1u; i < active_last; i++) {
		if (up[i] < up[i - 1u] + P2D_CUSTOM_MIN_POINT_GAP_C)
			return -ERANGE;
	}
	return 0;
}

static inline int p2d_native_curve_endpoint_validate(const u8 *table)
{
	int ret;

	if (!table)
		return -EINVAL;
	ret = p2d_native_curve_endpoint_validate_channel(table, 0x00u,
							 P2D_CUSTOM_CPU_END_MAX_TEMP_C);
	if (ret)
		return ret;
	return p2d_native_curve_endpoint_validate_channel(table, 0x30u,
							 P2D_CUSTOM_GPU_END_MAX_TEMP_C);
}

static inline int p2d_native_curve_validate_layout(const u8 *table, bool xmg)
{
	int ret;

	if (!table)
		return -EINVAL;
	if (xmg) {
		ret = p2d_native_curve_validate_xmg_channel(table, 0x00u);
		if (ret)
			return ret;
		return p2d_native_curve_validate_xmg_channel(table, 0x30u);
	}
	ret = p2d_native_curve_validate_legacy_channel(table, 0x00u);
	if (ret)
		return ret;
	return p2d_native_curve_validate_legacy_channel(table, 0x30u);
}

static inline int p2d_native_curve_validate(const u8 *table)
{
	if (!table)
		return -EINVAL;
	if (!p2d_native_curve_validate_layout(table, false))
		return 0;
	if (!p2d_native_curve_validate_layout(table, true))
		return 0;
	return -ERANGE;
}

#include "xmg_known_fan_profiles.h"

#endif /* XMG_P2D_FAN_TABLE_STATE_H */
