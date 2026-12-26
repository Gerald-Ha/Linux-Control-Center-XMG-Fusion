// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani
/*
 * xmg_battery_lifecycle - Native XMG FUSION E24 battery
 * charging-profile control (High Capacity 0x00 / Balanced 0x10 / Eco 0x20).
 *
 * Design and hardware safety constraints (derived from physically
 * validated hardware research):
 *  - exact DMI/BIOS/EC fingerprint and ACPI INOU0000; no EC access at load;
 *  - sysfs /sys/kernel/xmg_battery_lifecycle/{control (write-only root),
 *    status (world-readable read-only state), sample (root-only)};
 *  - read allowlist: 0x0741, 0x07A6, 0x07B9, 0x07D0, 0x0494, 0x0704, 0x0705;
 *  - writes only fixed ECRW sites for 0x0741 bit0 ownership and 0x07A6 bits 5:4;
 *  - RMW preserves every non-profile bit incl. bit3; readback verifies target
 *    and unchanged non-profile bits; invariants 0x07B9/0x07D0/BTP0/0x0494 must be 0;
 *  - firmware reverts 0x07A6 to High Capacity after ownership release, so a
 *    selected non-High profile is retained by holding ownership (HOLD_ACTIVE),
 *    or written under an already-active fan ownership (FOREIGN_ACTIVE);
 *  - owns no periodic EC writes and no infinite research session: each command
 *    is a short bounded sequence with readback; persistent ownership is held
 *    deliberately with a module reference until release/restore, and the
 *    fan-custom watchdog remains responsible for its own ownership session.
 */
#include <linux/acpi.h>
#include <linux/delay.h>
#include <linux/dmi.h>
#include <linux/errno.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/kobject.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/notifier.h>
#include <linux/suspend.h>

#define XMG_INOU_HID "INOU0000"
#define XMG_TARGET_VENDOR "SchenkerTechnologiesGmbH"
#define XMG_TARGET_PRODUCT "XMG FUSION (E24)"
#define XMG_TARGET_SKU "XFU15E24"
#define XMG_TARGET_BOARD_VENDOR "NB02"
#define XMG_TARGET_BOARD "GM5IXxA"
#define XMG_TARGET_BIOS "N.1.07A08"
#define XMG_TARGET_BIOS_DATE "11/06/2024"
#define XMG_TARGET_EC "1.23"

/* E24 charging-profile registers. For a new board, verify the register
 * map, profile masks, and ownership sequence together before enabling writes. */
#define REG_OWN 0x0741
#define REG_PROFILE 0x07a6
#define REG_CGLM 0x07b9
#define REG_DOWN 0x07d0
#define REG_ALERT 0x0494
#define REG_BTP0_L 0x0704
#define REG_BTP0_H 0x0705
#define OWN_BIT 0x01
#define OWN_BIT2 0x04
#define PROFILE_MASK 0x30
#define PROFILE_NON_MASK 0xcf
#define POLL_COUNT 10
#define POLL_US_MIN 100000
#define POLL_US_MAX 110000
#define SETTLE_US 6000

enum bat_mode { BAT_IDLE, BAT_HOLD_ACTIVE, BAT_FOREIGN_ACTIVE, BAT_SUSPENDED_HOLD, BAT_FAIL_CLOSED };

struct bat_state {
	struct acpi_device *adev;
	struct kobject *kobj;
	struct mutex lock;
	enum bat_mode mode;
	bool ref_held;
	bool shutting_down;
	u8 desired_bits;
	u8 nonprofile_bits;
	u8 last_profile_raw;
	u8 ownership_raw;
	u8 committed_profile_bits;
	unsigned int writes_total;
	unsigned int own_writes;
	unsigned int profile_writes;
	int last_error;
	char last_code[64];
};
static struct bat_state bat;

static bool dmi_matches(int field, const char *expected)
{
	const char *v = dmi_get_system_info(field);
	return v && !strcmp(v, expected);
}
static bool hardware_compatible(void)
{
	return dmi_matches(DMI_SYS_VENDOR, XMG_TARGET_VENDOR) &&
	       dmi_matches(DMI_PRODUCT_NAME, XMG_TARGET_PRODUCT) &&
	       dmi_matches(DMI_PRODUCT_SKU, XMG_TARGET_SKU) &&
	       dmi_matches(DMI_BOARD_VENDOR, XMG_TARGET_BOARD_VENDOR) &&
	       dmi_matches(DMI_BOARD_NAME, XMG_TARGET_BOARD) &&
	       dmi_matches(DMI_BIOS_VERSION, XMG_TARGET_BIOS) &&
	       dmi_matches(DMI_BIOS_DATE, XMG_TARGET_BIOS_DATE) &&
	       dmi_matches(DMI_EC_FIRMWARE_RELEASE, XMG_TARGET_EC);
}
static const char *mode_name(enum bat_mode m)
{
	switch (m) {
	case BAT_IDLE: return "IDLE";
	case BAT_HOLD_ACTIVE: return "HOLD_ACTIVE";
	case BAT_FOREIGN_ACTIVE: return "FOREIGN_ACTIVE";
	case BAT_SUSPENDED_HOLD: return "SUSPENDED_HOLD";
	case BAT_FAIL_CLOSED: return "FAIL_CLOSED";
	}
	return "UNKNOWN";
}
static bool own_inactive(u8 v) { return v == 0x00 || v == 0x04; }
static bool own_active(u8 v) { return v == 0x01 || v == 0x05; }
static bool bits_known(u8 bits) { return bits == 0x00 || bits == 0x10 || bits == 0x20; }
static u8 bits_from_index(unsigned int i)
{
	if (i == 0) return 0x00;
	if (i == 1) return 0x10;
	if (i == 2) return 0x20;
	return 0xff;
}

static int ecrr(u16 addr, u8 *out)
{
	union acpi_object arg;
	struct acpi_object_list args;
	unsigned long long val = 0;
	acpi_status st;
	if (!bat.adev || !out)
		return -ENODEV;
	if (addr != REG_OWN && addr != REG_PROFILE && addr != REG_CGLM && addr != REG_DOWN &&
	    addr != REG_ALERT && addr != REG_BTP0_L && addr != REG_BTP0_H)
		return -EINVAL;
	arg.type = ACPI_TYPE_INTEGER; arg.integer.value = addr;
	args.count = 1; args.pointer = &arg;
	st = acpi_evaluate_integer(bat.adev->handle, "ECRR", &args, &val);
	if (ACPI_FAILURE(st) || val > 0xff)
		return -EIO;
	*out = (u8)val;
	return 0;
}

static int ecrw_own(u8 value)
{
	union acpi_object a[2];
	struct acpi_object_list args;
	acpi_status st;
	if (!bat.adev || !(value == 0x00 || value == 0x01 || value == 0x04 || value == 0x05))
		return -EINVAL;
	a[0].type = ACPI_TYPE_INTEGER; a[0].integer.value = REG_OWN;
	a[1].type = ACPI_TYPE_INTEGER; a[1].integer.value = value;
	args.count = 2; args.pointer = a;
	bat.own_writes++;
	bat.writes_total++;
	pr_info("xmg_battery_lifecycle: ECRW(0x%04x, 0x%02x)\n", REG_OWN, value);
	st = acpi_evaluate_object(bat.adev->handle, "ECRW", &args, NULL);
	if (ACPI_FAILURE(st))
		return -EIO;
	usleep_range(SETTLE_US, SETTLE_US + 1000);
	return 0;
}

static int ecrw_profile(u8 value)
{
	union acpi_object a[2];
	struct acpi_object_list args;
	acpi_status st;
	if (!bat.adev || !bits_known(value & PROFILE_MASK))
		return -EINVAL;
	a[0].type = ACPI_TYPE_INTEGER; a[0].integer.value = REG_PROFILE;
	a[1].type = ACPI_TYPE_INTEGER; a[1].integer.value = value;
	args.count = 2; args.pointer = a;
	bat.profile_writes++;
	bat.writes_total++;
	pr_info("xmg_battery_lifecycle: ECRW(0x%04x, 0x%02x)\n", REG_PROFILE, value);
	st = acpi_evaluate_object(bat.adev->handle, "ECRW", &args, NULL);
	if (ACPI_FAILURE(st))
		return -EIO;
	usleep_range(SETTLE_US, SETTLE_US + 1000);
	return 0;
}

struct regs { u8 own, prof, cglm, down, alert, btp0l, btp0h; };

static int read_regs(struct regs *r)
{
	int ret;
	memset(r, 0, sizeof(*r));
	if ((ret = ecrr(REG_OWN, &r->own))) return ret;
	if ((ret = ecrr(REG_PROFILE, &r->prof))) return ret;
	if ((ret = ecrr(REG_CGLM, &r->cglm))) return ret;
	if ((ret = ecrr(REG_DOWN, &r->down))) return ret;
	if ((ret = ecrr(REG_ALERT, &r->alert))) return ret;
	if ((ret = ecrr(REG_BTP0_L, &r->btp0l))) return ret;
	if ((ret = ecrr(REG_BTP0_H, &r->btp0h))) return ret;
	bat.last_profile_raw = r->prof;
	bat.ownership_raw = r->own;
	bat.nonprofile_bits = r->prof & PROFILE_NON_MASK;
	return 0;
}

static int check_invariants(const struct regs *r)
{
	if (r->cglm != 0x00 || r->down != 0x00 || r->alert != 0x00 ||
	    r->btp0l != 0x00 || r->btp0h != 0x00)
		return -EPERM;
	if (!bits_known(r->prof & PROFILE_MASK))
		return -EOPNOTSUPP;
	return 0;
}

static int fail_closed(int err, const char *code)
{
	bat.mode = BAT_FAIL_CLOSED;
	bat.last_error = err;
	strncpy(bat.last_code, code, sizeof(bat.last_code) - 1);
	bat.last_code[sizeof(bat.last_code) - 1] = '\0';
	if (!bat.ref_held) {
		if (try_module_get(THIS_MODULE))
			bat.ref_held = true;
	}
	pr_err("xmg_battery_lifecycle: FAIL_CLOSED err=%d code=%s writes=%u\n", err, code, bat.writes_total);
	return err;
}

static void drop_ref_if_idle(void)
{
	if (bat.ref_held && bat.mode == BAT_IDLE) {
		bat.ref_held = false;
		module_put(THIS_MODULE);
	}
}

/* Take the module reference BEFORE any hardware write so rmmod cannot race
 * an actively mutating sysfs store and leave orphaned ownership/profile. */
static int ensure_ref(void)
{
	if (bat.ref_held)
		return 0;
	if (!try_module_get(THIS_MODULE))
		return -ENODEV;
	bat.ref_held = true;
	return 0;
}

/* Firmware reverts 0x07A6 to High ~2 s after ownership release. Wait
 * read-only for that documented firmware behavior before declaring an
 * inactive-profile mismatch (no writes in this wait). */
static int wait_profile_high(unsigned int max_ms)
{
	unsigned int waited = 0;
	u8 cur = 0;
	int ret;
	while (waited <= max_ms) {
		ret = ecrr(REG_PROFILE, &cur);
		if (ret) return ret;
		bat.last_profile_raw = cur;
		if ((cur & PROFILE_MASK) == 0x00)
			return 0;
		usleep_range(50000, 60000);
		waited += 50;
	}
	return -ETIMEDOUT;
}

static int poll_own(bool want_active, u8 orig, u8 *after)
{
	u8 cur = 0;
	int i, ret;
	for (i = 0; i < POLL_COUNT; i++) {
		ret = ecrr(REG_OWN, &cur);
		if (ret) return ret;
		if ((want_active ? own_active(cur) : own_inactive(cur))) {
			/* Preserve bits other than bit0/bit2 across transition; bit2
			 * may legally change in either direction on this EC. */
			u8 mask = (u8)~(OWN_BIT | OWN_BIT2);
			if ((cur & mask) == (orig & mask)) {
				if (after) *after = cur;
				return 0;
			}
		}
		usleep_range(POLL_US_MIN, POLL_US_MAX);
	}
	return -ETIMEDOUT;
}

static int poll_profile(u8 want_bits, u8 want_nonprofile, u8 *after)
{
	u8 cur = 0;
	int i, ret;
	for (i = 0; i < POLL_COUNT; i++) {
		ret = ecrr(REG_PROFILE, &cur);
		if (ret) return ret;
		if ((cur & PROFILE_MASK) == want_bits &&
		    (cur & PROFILE_NON_MASK) == (want_nonprofile & PROFILE_NON_MASK)) {
			if (after) *after = cur;
			return 0;
		}
		usleep_range(POLL_US_MIN, POLL_US_MAX);
	}
	return -ETIMEDOUT;
}

static int write_profile_bits(u8 target_bits, const struct regs *r)
{
	u8 value, after = 0;
	int ret;
	if (!bits_known(target_bits))
		return -EINVAL;
	if ((r->prof & PROFILE_MASK) == target_bits) {
		bat.last_profile_raw = r->prof;
		return 0;
	}
	value = (u8)((r->prof & PROFILE_NON_MASK) | target_bits);
	ret = ecrw_profile(value);
	if (ret) return ret;
	ret = poll_profile(target_bits, r->prof & PROFILE_NON_MASK, &after);
	if (ret) return ret;
	bat.last_profile_raw = after;
	return 0;
}

static int acquire_ownership(struct regs *r)
{
	u8 target, after = 0;
	int ret;
	if (!own_inactive(r->own))
		return -EBUSY;
	target = (u8)((r->own & ~OWN_BIT) | OWN_BIT);
	if (target != 0x01 && target != 0x05)
		return -EPERM;
	ret = ecrw_own(target);
	if (ret) return ret;
	ret = poll_own(true, r->own, &after);
	if (ret) return ret;
	bat.ownership_raw = after;
	return 0;
}

static int release_ownership(struct regs *r)
{
	u8 target, after = 0;
	int ret;
	if (!own_active(r->own))
		return -EBUSY;
	target = (u8)(r->own & ~OWN_BIT);
	ret = ecrw_own(target);
	if (ret) return ret;
	ret = poll_own(false, r->own, &after);
	if (ret) return ret;
	bat.ownership_raw = after;
	return 0;
}

/* Apply target bits through the product state machine. Caller holds bat.lock. */
static int do_set(unsigned int idx)
{
	u8 target = bits_from_index(idx);
	struct regs r;
	int ret;
	if (target == 0xff)
		return -EINVAL;
	ret = read_regs(&r);
	if (ret) return fail_closed(ret, "read_error");
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "invariant_nonzero");

	if (bat.mode == BAT_FAIL_CLOSED)
		return -EIO;

	if (own_inactive(r.own)) {
		if (bat.mode == BAT_HOLD_ACTIVE) {
			/* Ownership unexpectedly inactive while hold expected. */
			return fail_closed(-EIO, "hold_ownership_lost");
		}
		if (target == 0x00) {
			/* Requesting firmware default while ownership inactive:
			 * firmware reverts to High within ~2 s after release; wait
			 * read-only for that documented transition before failing. */
			if ((r.prof & PROFILE_MASK) != 0x00) {
				int wret = wait_profile_high(3000);
				if (wret)
					return fail_closed(-EIO, "inactive_profile_not_default_after_wait");
			}
			bat.desired_bits = 0x00;
			bat.mode = BAT_IDLE;
			bat.last_error = 0;
			bat.committed_profile_bits = 0x00;
			strcpy(bat.last_code, "idle_profile_high");
			drop_ref_if_idle();
			return 0;
		}
		if (bat.mode == BAT_FOREIGN_ACTIVE)
			return fail_closed(-EIO, "foreign_ownership_lost");
		ret = ensure_ref();
		if (ret) return -ENODEV;
		/* Acquire ownership, then set target profile (retain ownership). */
		ret = acquire_ownership(&r);
		if (ret) return fail_closed(ret, "acquire_ownership_failed");
		/* Re-read profile after ownership acquisition. */
		ret = ecrr(REG_PROFILE, &r.prof);
		if (ret) return fail_closed(ret, "profile_read_after_acquire_failed");
		if ((r.prof & PROFILE_NON_MASK) != bat.nonprofile_bits)
			return fail_closed(-EIO, "nonprofile_changed_after_acquire");
		ret = write_profile_bits(target, &r);
		if (ret) return fail_closed(ret, "profile_write_failed");
		bat.desired_bits = target;
		bat.committed_profile_bits = target;
		bat.mode = BAT_HOLD_ACTIVE;
		bat.last_error = 0;
		strcpy(bat.last_code, "hold_active_profile_set");
		if (!bat.ref_held) {
			if (!try_module_get(THIS_MODULE))
				return fail_closed(-ENODEV, "module_ref_failed");
			bat.ref_held = true;
		}
		pr_info("xmg_battery_lifecycle: HOLD_ACTIVE profile bits=0x%02x raw=0x%02x writes=%u\n",
			target, bat.last_profile_raw, bat.writes_total);
		return 0;
	}

	/* Ownership is active. Only our own hold or an explicitly coordinated
	 * fan-custom foreign ownership may be modified. */
	if (bat.mode == BAT_IDLE || bat.mode == BAT_SUSPENDED_HOLD)
		return fail_closed(-EBUSY, "unknown_active_ownership");
	if (bat.mode == BAT_HOLD_ACTIVE || bat.mode == BAT_FOREIGN_ACTIVE) {
		ret = ensure_ref();
		if (ret) return -ENODEV;
		ret = write_profile_bits(target, &r);
		if (ret) return fail_closed(ret, "profile_write_active_failed");
		bat.desired_bits = target;
		bat.committed_profile_bits = target;
		if (target == 0x00 && bat.mode == BAT_HOLD_ACTIVE) {
			/* Return to firmware automatic: high bits verified, then release. */
			ret = ecrr(REG_OWN, &r.own);
			if (ret) return fail_closed(ret, "own_read_release_failed");
			ret = release_ownership(&r);
			if (ret) return fail_closed(ret, "ownership_release_failed");
			/* Firmware default high after release; verify profile bits high. */
			usleep_range(100000, 120000);
			ret = ecrr(REG_PROFILE, &r.prof);
			if (ret) return fail_closed(ret, "profile_read_after_release_failed");
			bat.last_profile_raw = r.prof;
			if ((r.prof & PROFILE_MASK) != 0x00)
				return fail_closed(-EIO, "profile_not_high_after_release");
			bat.mode = BAT_IDLE;
			bat.last_error = 0;
			strcpy(bat.last_code, "released_firmware_high");
			drop_ref_if_idle();
			return 0;
		}
		bat.last_error = 0;
		strcpy(bat.last_code, bat.mode == BAT_HOLD_ACTIVE ? "hold_profile_updated" : "foreign_profile_updated");
		if (!bat.ref_held) {
			if (!try_module_get(THIS_MODULE))
				return fail_closed(-ENODEV, "module_ref_failed");
			bat.ref_held = true;
		}
		return 0;
	}
	return fail_closed(-EBUSY, "unexpected_mode");
}

static int do_foreign_set(unsigned int idx)
{
	u8 target = bits_from_index(idx);
	struct regs r;
	int ret;
	if (target == 0xff)
		return -EINVAL;
	ret = read_regs(&r);
	if (ret) return fail_closed(ret, "read_error");
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "invariant_nonzero");
	if (!own_active(r.own))
		return -EBUSY;
	if (bat.mode == BAT_HOLD_ACTIVE)
		return -EBUSY; /* battery module itself holds ownership; not a foreign owner */
	ret = ensure_ref();
	if (ret) return -ENODEV;
	ret = write_profile_bits(target, &r);
	if (ret) return fail_closed(ret, "foreign_profile_write_failed");
	bat.desired_bits = target;
	bat.committed_profile_bits = target;
	bat.mode = BAT_FOREIGN_ACTIVE;
	bat.last_error = 0;
	strcpy(bat.last_code, "foreign_active_profile_set");
	return 0;
}

static int do_release_temp(void)
{
	struct regs r;
	int ret;
	if (bat.mode != BAT_HOLD_ACTIVE)
		return -EBUSY;
	ret = read_regs(&r);
	if (ret) return fail_closed(ret, "read_error");
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "invariant_nonzero");
	if (!own_active(r.own))
		return fail_closed(-EIO, "hold_ownership_missing");
	ret = release_ownership(&r);
	if (ret) return fail_closed(ret, "release_temp_failed");
	bat.mode = BAT_SUSPENDED_HOLD;
	bat.last_error = 0;
	strcpy(bat.last_code, "hold_released_temp");
	pr_info("xmg_battery_lifecycle: HOLD released temporarily desired=0x%02x\n", bat.desired_bits);
	return 0;
}

static int do_hold_resume(void)
{
	struct regs r;
	int ret;
	if (bat.mode != BAT_SUSPENDED_HOLD)
		return -EBUSY;
	ret = read_regs(&r);
	if (ret) return fail_closed(ret, "read_error");
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "invariant_nonzero");
	if (!own_inactive(r.own))
		return fail_closed(-EBUSY, "resume_ownership_not_inactive");
	if (bat.desired_bits == 0x00) {
		if ((r.prof & PROFILE_MASK) != 0x00) {
			int wret = wait_profile_high(3000);
			if (wret)
				return fail_closed(-EIO, "resume_default_profile_not_high");
		}
		bat.mode = BAT_IDLE;
		bat.last_error = 0;
		strcpy(bat.last_code, "hold_resume_default_idle");
		drop_ref_if_idle();
		return 0;
	}
	ret = ensure_ref();
	if (ret) return -ENODEV;
	ret = acquire_ownership(&r);
	if (ret) return fail_closed(ret, "resume_acquire_failed");
	ret = ecrr(REG_PROFILE, &r.prof);
	if (ret) return fail_closed(ret, "resume_profile_read_failed");
	if ((r.prof & PROFILE_NON_MASK) != bat.nonprofile_bits)
		return fail_closed(-EIO, "resume_nonprofile_changed");
	ret = write_profile_bits(bat.desired_bits, &r);
	if (ret) return fail_closed(ret, "resume_profile_write_failed");
	bat.mode = BAT_HOLD_ACTIVE;
	bat.last_error = 0;
	strcpy(bat.last_code, "hold_resumed");
	pr_info("xmg_battery_lifecycle: HOLD resumed profile bits=0x%02x writes=%u\n",
		bat.desired_bits, bat.writes_total);
	return 0;
}

static int do_reconcile(void)
{
	struct regs r;
	int ret;
	ret = read_regs(&r);
	if (ret) return fail_closed(ret, "read_error");
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "invariant_nonzero");
	if (bat.mode == BAT_FOREIGN_ACTIVE && own_inactive(r.own)) {
		/* Fan custom session ended/released ownership: restore battery hold. */
		bat.mode = BAT_SUSPENDED_HOLD;
		return do_hold_resume();
	}
	if (bat.mode == BAT_HOLD_ACTIVE) {
		if (!own_active(r.own))
			return fail_closed(-EIO, "hold_ownership_lost_reconcile");
		if ((r.prof & PROFILE_MASK) != bat.desired_bits)
			return fail_closed(-EIO, "hold_profile_mismatch_reconcile");
		bat.last_error = 0;
		strcpy(bat.last_code, "hold_reconciled_ok");
		return 0;
	}
	if (bat.mode == BAT_SUSPENDED_HOLD)
		return do_hold_resume();
	if (bat.mode == BAT_FOREIGN_ACTIVE) {
		if (!own_active(r.own))
			return fail_closed(-EIO, "foreign_ownership_lost_reconcile");
		if ((r.prof & PROFILE_MASK) != bat.desired_bits)
			return fail_closed(-EIO, "foreign_profile_mismatch_reconcile");
		bat.last_error = 0;
		strcpy(bat.last_code, "foreign_reconciled_ok");
		return 0;
	}
	/* IDLE: read-only verification of automatic defaults. */
	if (!own_inactive(r.own))
		return fail_closed(-EBUSY, "idle_unknown_ownership");
	if ((r.prof & PROFILE_MASK) != 0x00)
		return fail_closed(-EIO, "idle_profile_not_high");
	bat.last_error = 0;
	strcpy(bat.last_code, "idle_ok");
	return 0;
}

static int do_recover_default(void)
{
	struct regs r;
	int ret;
	ret = ensure_ref();
	if (ret) return -ENODEV;
	ret = read_regs(&r);
	if (ret) { bat.mode = BAT_FAIL_CLOSED; bat.last_error = ret; strcpy(bat.last_code, "recover_read_error"); return ret; }
	ret = check_invariants(&r);
	if (ret) return fail_closed(ret, "recover_invariant_nonzero");
	if (own_inactive(r.own)) {
		if ((r.prof & PROFILE_MASK) != 0x00) {
			/* Firmware may not have reverted yet or an inactive profile
			 * remained; explicitly take ownership, write High, release. */
			ret = acquire_ownership(&r);
			if (ret) return fail_closed(ret, "recover_acquire_failed");
			ret = ecrr(REG_OWN, &r.own);
			if (ret) return fail_closed(ret, "recover_own_reread_failed");
			ret = ecrr(REG_PROFILE, &r.prof);
			if (ret) return fail_closed(ret, "recover_profile_read_failed");
		}
	}
	if (own_active(r.own)) {
		u8 after = 0;
		u8 value = (u8)((r.prof & PROFILE_NON_MASK) | 0x00);
		if ((r.prof & PROFILE_MASK) != 0x00) {
			ret = ecrw_profile(value);
			if (ret) return fail_closed(ret, "recover_profile_write_failed");
			ret = poll_profile(0x00, r.prof & PROFILE_NON_MASK, &after);
			if (ret) return fail_closed(ret, "recover_profile_readback_failed");
			bat.last_profile_raw = after;
		}
		ret = release_ownership(&r);
		if (ret) return fail_closed(ret, "recover_ownership_release_failed");
	}
	usleep_range(100000, 120000);
	ret = ecrr(REG_PROFILE, &r.prof);
	if (ret) return fail_closed(ret, "recover_final_profile_read_failed");
	bat.last_profile_raw = r.prof;
	ret = ecrr(REG_OWN, &r.own);
	if (ret) return fail_closed(ret, "recover_final_own_read_failed");
	if (!own_inactive(r.own) || (r.prof & PROFILE_MASK) != 0x00)
		return fail_closed(-EIO, "recover_final_state_not_high_inactive");
	bat.mode = BAT_IDLE;
	bat.desired_bits = 0x00;
	bat.committed_profile_bits = 0x00;
	bat.last_error = 0;
	strcpy(bat.last_code, "recover_default_verified_high");
	drop_ref_if_idle();
	pr_info("xmg_battery_lifecycle: restore default verified high writes=%u\n", bat.writes_total);
	return 0;
}

/* Prepare-time safety for system suspend/hibernate: never leave battery-held
 * ownership active across sleep. On resume the service tick (or explicit
 * recover_default) decides reapply according to user persistence options. */
static int bat_pm_notify(struct notifier_block *nb, unsigned long action, void *data)
{
	if (action == PM_SUSPEND_PREPARE || action == PM_HIBERNATION_PREPARE) {
		mutex_lock(&bat.lock);
		if (bat.mode == BAT_HOLD_ACTIVE) {
			(void)do_release_temp();
			pr_info("xmg_battery_lifecycle: PM prepare released hold (mode=%s)\n", mode_name(bat.mode));
		}
		mutex_unlock(&bat.lock);
	}
	return NOTIFY_DONE;
}
static struct notifier_block bat_pm_nb = { .notifier_call = bat_pm_notify };

static ssize_t control_store(struct kobject *kobj, struct kobj_attribute *attr,
			     const char *buf, size_t count)
{
	char cmd[32], arg[32];
	int ret = -EINVAL;
	size_t len = count;
	char raw[64];
	unsigned int idx = 0;
	mutex_lock(&bat.lock);
	if (bat.shutting_down) { ret = -ENODEV; goto out; }
	if (len && buf[len - 1] == '\n') len--;
	if (len == 0 || len >= sizeof(raw)) { ret = -EINVAL; goto out; }
	memcpy(raw, buf, len); raw[len] = 0;
	cmd[0] = arg[0] = 0;
	if (sscanf(raw, "%31s %31s", cmd, arg) < 1) { ret = -EINVAL; goto out; }
	if (bat.mode == BAT_FAIL_CLOSED && strcmp(cmd, "recover_default") != 0 &&
	    strcmp(cmd, "sample") != 0) {
		ret = -EIO; goto out;
	}
	if (!strcmp(cmd, "set")) {
		if (kstrtouint(arg, 10, &idx)) ret = -EINVAL; else ret = do_set(idx);
	} else if (!strcmp(cmd, "foreign_set")) {
		if (kstrtouint(arg, 10, &idx)) ret = -EINVAL; else ret = do_foreign_set(idx);
	} else if (!strcmp(cmd, "restore_default")) {
		ret = do_set(0);
	} else if (!strcmp(cmd, "release_temp")) {
		ret = do_release_temp();
	} else if (!strcmp(cmd, "hold_resume")) {
		ret = do_hold_resume();
	} else if (!strcmp(cmd, "reconcile")) {
		ret = do_reconcile();
	} else if (!strcmp(cmd, "recover_default")) {
		ret = do_recover_default();
	} else {
		ret = -EINVAL;
	}
out:
	mutex_unlock(&bat.lock);
	return ret < 0 ? ret : (ssize_t)count;
}

static ssize_t status_show(struct kobject *kobj, struct kobj_attribute *attr, char *buf)
{
	int n;
	mutex_lock(&bat.lock);
	n = sysfs_emit(buf,
		"mode=%s\n"
		"desired_bits=0x%02x\n"
		"committed_profile_bits=0x%02x\n"
		"last_profile_raw=0x%02x\n"
		"nonprofile_bits=0x%02x\n"
		"ownership_raw=0x%02x\n"
		"writes_total=%u\n"
		"own_writes=%u\n"
		"profile_writes=%u\n"
		"module_ref_held=%u\n"
		"last_error=%d\n"
		"last_code=%s\n",
		mode_name(bat.mode), bat.desired_bits, bat.committed_profile_bits,
		bat.last_profile_raw, bat.nonprofile_bits, bat.ownership_raw,
		bat.writes_total, bat.own_writes, bat.profile_writes,
		bat.ref_held ? 1u : 0u, bat.last_error, bat.last_code);
	mutex_unlock(&bat.lock);
	return n;
}

static ssize_t sample_show(struct kobject *kobj, struct kobj_attribute *attr, char *buf)
{
	struct regs r;
	int ret;
	mutex_lock(&bat.lock);
	ret = read_regs(&r);
	mutex_unlock(&bat.lock);
	if (ret) return ret;
	return sysfs_emit(buf, "0x0741=0x%02x\n0x07a6=0x%02x\n0x07b9=0x%02x\n0x07d0=0x%02x\n0x0494=0x%02x\n0x0704=0x%02x\n0x0705=0x%02x\n",
		r.own, r.prof, r.cglm, r.down, r.alert, r.btp0l, r.btp0h);
}

static struct kobj_attribute control_attr = __ATTR(control, 0200, NULL, control_store);
/* status is read-only telemetry and safe for the unprivileged GUI/tray to
 * display the current charging mode; control stays write-only root and the
 * live EC sample stays root-only. No hardware logic changes. */
static struct kobj_attribute status_attr = __ATTR(status, 0444, status_show, NULL);
static struct kobj_attribute sample_attr = __ATTR(sample, 0400, sample_show, NULL);
static struct attribute *attrs[] = { &control_attr.attr, &status_attr.attr, &sample_attr.attr, NULL };
static const struct attribute_group attr_group = { .attrs = attrs };

static int __init xmg_battery_lifecycle_init(void)
{
	int ret;
	if (!hardware_compatible()) {
		pr_err("xmg_battery_lifecycle: unknown hardware/firmware; refusing load (no EC access)\n");
		return -ENODEV;
	}
	memset(&bat, 0, sizeof(bat));
	mutex_init(&bat.lock);
	bat.mode = BAT_IDLE;
	strcpy(bat.last_code, "idle_initial");
	bat.adev = acpi_dev_get_first_match_dev(XMG_INOU_HID, NULL, -1);
	if (!bat.adev) {
		pr_err("xmg_battery_lifecycle: ACPI %s not found (no EC access)\n", XMG_INOU_HID);
		return -ENODEV;
	}
	bat.kobj = kobject_create_and_add("xmg_battery_lifecycle", kernel_kobj);
	if (!bat.kobj) { acpi_dev_put(bat.adev); bat.adev = NULL; return -ENOMEM; }
	ret = sysfs_create_group(bat.kobj, &attr_group);
	if (ret) { kobject_put(bat.kobj); acpi_dev_put(bat.adev); bat.adev = NULL; return ret; }
	ret = register_pm_notifier(&bat_pm_nb);
	if (ret) {
		sysfs_remove_group(bat.kobj, &attr_group);
		kobject_put(bat.kobj);
		acpi_dev_put(bat.adev); bat.adev = NULL;
		return ret;
	}
	pr_info("xmg_battery_lifecycle: loaded (no EC access at load; root-only control 0200/sample 0400, read-only status 0444)\n");
	return 0;
}

static void __exit xmg_battery_lifecycle_exit(void)
{
	unregister_pm_notifier(&bat_pm_nb);
	mutex_lock(&bat.lock);
	if (bat.mode != BAT_IDLE)
		pr_warn("xmg_battery_lifecycle: unload with non-IDLE mode=%s (should be prevented by module ref)\n", mode_name(bat.mode));
	bat.shutting_down = true;
	sysfs_remove_group(bat.kobj, &attr_group);
	kobject_put(bat.kobj);
	if (bat.adev) { acpi_dev_put(bat.adev); bat.adev = NULL; }
	mutex_unlock(&bat.lock);
	pr_info("xmg_battery_lifecycle: unloaded (no hardware access during removal)\n");
}

module_init(xmg_battery_lifecycle_init);
module_exit(xmg_battery_lifecycle_exit);
MODULE_AUTHOR("Gerald Hasani");
MODULE_DESCRIPTION("XMG FUSION E24 battery charging profile controller");
MODULE_LICENSE("GPL");
