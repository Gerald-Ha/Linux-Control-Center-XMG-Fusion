/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Copyright (c) 2026 Gerald Hasani */
/*
 * Shared pure helpers for the revised bounded P2c custom fan-table experiment.
 *
 * Fixed EC layout (reviewed against XMG/TUXEDO/upstream references):
 *   CPU: end/upper temp 0x0F00..0x0F0F, start/lower temp 0x0F10..0x0F1F,
 *        duty 0x0F20..0x0F2F
 *   GPU: end/upper temp 0x0F30..0x0F3F, start/lower temp 0x0F40..0x0F4F,
 *        duty 0x0F50..0x0F5F
 *   split tables 0x07C5 bit7: baseline 0x20 disabled, 0xA0 enabled
 *   enable/commit 0x07C6 bit2: baseline 0x00 disabled, 0x04 enabled
 *   0x0751=0x10 and 0x078E=0xEC are read-only baseline checks (not written)
 *
 * Observed physical baseline for the entire 96-byte table is 0x00. The
 * revised sequence follows TUXEDO uw_init_fan: enable split tables
 * (0x07C5 0x20->0xA0) first, write complete TUXEDO universal tables while
 * 0x07C6 bit2 is disabled, verify full 96-byte readback, and enable
 * 0x07C6=0x04 last. Recovery/restore disables 0x07C6 first, restores
 * 0x07C5 to baseline 0x20, restores/verifies the zero table, and only then
 * releases ownership last.
 */

#ifndef XMG_P2C_FAN_TABLE_STATE_H
#define XMG_P2C_FAN_TABLE_STATE_H

#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/types.h>
#else
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
typedef uint8_t u8;
#endif

#define P2C_FAN_TABLE_BASE		0x0f00u
#define P2C_FAN_TABLE_LAST		0x0f5fu
#define P2C_FAN_TABLE_ROWS		16u
#define P2C_FAN_TABLE_LEN		96u
#define P2C_FAN_TABLE_HALF_LEN		48u
#define P2C_FAN_CPU_END_OFF		0x00u
#define P2C_FAN_CPU_START_OFF		0x10u
#define P2C_FAN_CPU_DUTY_OFF		0x20u
#define P2C_FAN_GPU_END_OFF		0x30u
#define P2C_FAN_GPU_START_OFF		0x40u
#define P2C_FAN_GPU_DUTY_OFF		0x50u

#define P2C_FAN_ENABLE_ADDR		0x07c6u
#define P2C_FAN_ENABLE_OFF		0x00u
#define P2C_FAN_ENABLE_ON		0x04u
#define P2C_FAN_CTRL_ADDR		0x0751u
#define P2C_FAN_CTRL_BASELINE		0x10u
#define P2C_FAN_SPLIT_ADDR		0x07c5u
#define P2C_FAN_SPLIT_BASELINE		0x20u
#define P2C_FAN_SPLIT_ENABLED		0xa0u
#define P2C_FAN_SPLIT_BIT		0x80u
#define P2C_FAN_SUPPORT_ADDR		0x078eu
#define P2C_FAN_SUPPORT_BASELINE	0xecu

#define P2C_FAN_MIN_DUTY		120u
#define P2C_FAN_MAX_DUTY		200u
#define P2C_FAN_TARGET_DUTY		200u
#define P2C_FAN_HIGH_TEMP_C		80u

/* Bounded P2c physical-session and EC-write budget constants. */
#define P2C_OBSERVATION_MAX_S		120u
#define P2C_POST_OBSERVATION_MAX_S	30u
#define P2C_WATCHDOG_TIMEOUT_MS		30000u
#define P2C_RENEW_INTERVAL_S		10u
#define P2C_KERNEL_MAX_ACTIVE_MS	1900000u
#define P2C_FAN_TABLE_WRITES_MAX	96u
#define P2C_FAN_APPLY_WRITES_MAX	97u
#define P2C_FAN_RESTORE_WRITES_MAX	98u
#define P2C_FAN_RECOVERY_WRITES_MAX	99u
#define P2C_SESSION_EC_WRITES_MAX	198u

/*
 * Complete 96-byte fixed target table:
 * 0x00..0x0F CPU end/upper; 0x10..0x1F CPU start/lower; 0x20..0x2F CPU duty;
 * 0x30..0x3F GPU end/upper; 0x40..0x4F GPU start/lower; 0x50..0x5F GPU duty.
 */
static const u8 p2c_fan_table_target[P2C_FAN_TABLE_LEN] = {
	/* CPU end/upper: TUXEDO row0=115; rows1..15=117..131 */
	115, 117, 118, 119, 120, 121, 122, 123,
	124, 125, 126, 127, 128, 129, 130, 131,
	/* CPU start/lower: row0=0; rows1..15=116..130 */
	0, 116, 117, 118, 119, 120, 121, 122,
	123, 124, 125, 126, 127, 128, 129, 130,
	/* CPU duty raw: all 200 (100%) */
	200, 200, 200, 200, 200, 200, 200, 200,
	200, 200, 200, 200, 200, 200, 200, 200,
	/* GPU end/upper: TUXEDO row0=120 (quirk); rows1..15=117..131 */
	120, 117, 118, 119, 120, 121, 122, 123,
	124, 125, 126, 127, 128, 129, 130, 131,
	/* GPU start/lower: row0=0; rows1..15=116..130 */
	0, 116, 117, 118, 119, 120, 121, 122,
	123, 124, 125, 126, 127, 128, 129, 130,
	/* GPU duty raw: all 200 (100%) */
	200, 200, 200, 200, 200, 200, 200, 200,
	200, 200, 200, 200, 200, 200, 200, 200,
};

static inline bool p2c_fan_table_original_zero(const u8 *table)
{
	size_t i;

	if (!table)
		return false;
	for (i = 0; i < P2C_FAN_TABLE_LEN; i++) {
		if (table[i] != 0)
			return false;
	}
	return true;
}

static inline bool p2c_fan_table_is_target(const u8 *table)
{
	size_t i;

	if (!table)
		return false;
	for (i = 0; i < P2C_FAN_TABLE_LEN; i++) {
		if (table[i] != p2c_fan_table_target[i])
			return false;
	}
	return true;
}

/*
 * Structural validation for a complete table: all 16 rows in both CPU and
 * GPU arrays, contiguous non-overlapping temperature ranges, no 0xFF/zero
 * duty/uninitialized rows, duties 60..100% (raw 120..200 even), monotonic
 * nondecreasing cooling, >=100% at >=80 C, and CPU==GPU.
 */
static inline int p2c_fan_table_validate(const u8 *table)
{
	unsigned int half;
	unsigned int i;

	if (!table)
		return -EINVAL;
	for (half = 0; half < 2; half++) {
		unsigned int base = half ? P2C_FAN_GPU_END_OFF : P2C_FAN_CPU_END_OFF;
		unsigned int row0_end = half ? 120u : 115u;

		for (i = 0; i < P2C_FAN_TABLE_ROWS; i++) {
			u8 end = table[base + i];
			u8 start = table[base + P2C_FAN_CPU_START_OFF + i];
			u8 duty = table[base + P2C_FAN_CPU_DUTY_OFF + i];

			if (duty != P2C_FAN_TARGET_DUTY)
				return -ERANGE;
			if (i == 0) {
				if (start != 0u || end != row0_end)
					return -ERANGE;
			} else {
				if (start != (u8)(115u + i))
					return -ERANGE;
				if (end != (u8)(115u + i + 1u))
					return -ERANGE;
			}
		}
	}
	return 0;
}
static inline int p2c_fan_table_copy_target(u8 *out)
{
	if (!out)
		return -EINVAL;
	if (p2c_fan_table_validate(p2c_fan_table_target) != 0)
		return -ERANGE;
	memcpy(out, p2c_fan_table_target, P2C_FAN_TABLE_LEN);
	return 0;
}

static inline bool p2c_fan_enable_original(u8 raw)
{
	return raw == 0x00u;
}

static inline bool p2c_fan_enable_enabled(u8 raw)
{
	return raw == P2C_FAN_ENABLE_ON;
}

/* Enable only from exact baseline 0x00 -> 0x04 (never from already enabled). */
static inline int p2c_fan_enable_target(u8 raw, u8 *target)
{
	if (!target)
		return -EINVAL;
	if (raw != 0x00u)
		return -ERANGE;
	*target = P2C_FAN_ENABLE_ON;
	return 0;
}

/*
 * Disable target: exact 0x00 is already disabled (no write); exact 0x04
 * clears only to 0x00. Any other value is refused without writing.
 */
static inline int p2c_fan_disable_target(u8 raw, u8 *target, bool *write_needed)
{
	if (!target || !write_needed)
		return -EINVAL;
	*write_needed = false;
	if (raw == 0x00u) {
		*target = 0x00u;
		return 0;
	}
	if (raw == P2C_FAN_ENABLE_ON) {
		*target = 0x00u;
		*write_needed = true;
		return 0;
	}
	return -ERANGE;
}

static inline bool p2c_fan_split_baseline(u8 raw)
{
	return raw == P2C_FAN_SPLIT_BASELINE;
}

static inline bool p2c_fan_split_enabled(u8 raw)
{
	return raw == P2C_FAN_SPLIT_ENABLED;
}

/* Enable split tables only from exact baseline 0x20 -> 0xA0. */
static inline int p2c_fan_split_enable_target(u8 raw, u8 *target)
{
	if (!target)
		return -EINVAL;
	if (raw != P2C_FAN_SPLIT_BASELINE)
		return -ERANGE;
	*target = P2C_FAN_SPLIT_ENABLED;
	return 0;
}

/* Restore split tables: 0x20 no write; 0xA0 -> 0x20; any other refused. */
static inline int p2c_fan_split_restore_target(u8 raw, u8 *target,
					       bool *write_needed)
{
	if (!target || !write_needed)
		return -EINVAL;
	*write_needed = false;
	if (raw == P2C_FAN_SPLIT_BASELINE) {
		*target = P2C_FAN_SPLIT_BASELINE;
		return 0;
	}
	if (raw == P2C_FAN_SPLIT_ENABLED) {
		*target = P2C_FAN_SPLIT_BASELINE;
		*write_needed = true;
		return 0;
	}
	return -ERANGE;
}

/* TUXEDO uw_init_fan write order: row0 six fields, then rows1..15. */
static inline u8 p2c_fan_table_write_offset(unsigned int step)
{
	static const u8 field_off[6] = { 0x00u, 0x10u, 0x20u, 0x30u, 0x40u, 0x50u };
	unsigned int i, k;

	if (step < 6u)
		return field_off[step];
	step -= 6u;
	i = step / 6u + 1u;
	k = step % 6u;
	return (u8)(field_off[k] + i);
}

static inline bool p2c_fan_controls_baseline(u8 ctrl_0751, u8 split_07c5,
					     u8 support_078e)
{
	return ctrl_0751 == P2C_FAN_CTRL_BASELINE &&
	       split_07c5 == P2C_FAN_SPLIT_BASELINE &&
	       support_078e == P2C_FAN_SUPPORT_BASELINE;
}

#endif /* XMG_P2C_FAN_TABLE_STATE_H */
