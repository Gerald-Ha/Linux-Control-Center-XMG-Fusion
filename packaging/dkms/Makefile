# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani
# Top-level external-module Makefile for the Debian DKMS source tree.
# The original per-module Makefiles remain in the repository; this builds both
# qualified modules from the assembled /usr/src tree without changing module logic.
obj-m += xmg_fan_lifecycle.o
xmg_fan_lifecycle-y := \
	kernel/xmg_fan_lifecycle/kernel_module/xmg_fan_lifecycle_main.o \
	kernel/xmg_fan_lifecycle/kernel_module/xmg_product_state.o \
	kernel/xmg_fan_lifecycle/kernel_module/xmg_product_controller.o

obj-m += xmg_battery_lifecycle.o
xmg_battery_lifecycle-y := kernel/xmg_battery_lifecycle/xmg_battery_lifecycle.o

ccflags-y += \
	-I$(src)/kernel/xmg_fan_lifecycle/kernel_module/kstubs \
	-I$(src)/kernel/xmg_fan_lifecycle/kernel_module \
	-I$(src)/kernel/xmg_fan_lifecycle \
	-I$(src)/kernel/xmg_recovery_candidate \
	-I$(src)/tools/p2a_ownership
