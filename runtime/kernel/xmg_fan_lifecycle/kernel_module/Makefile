# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani
obj-m += xmg_fan_lifecycle.o
xmg_fan_lifecycle-y := xmg_fan_lifecycle_main.o xmg_product_state.o xmg_product_controller.o
ccflags-y += -I$(src)/kstubs -I$(src)/.. -I$(src)/../../xmg_recovery_candidate \
	-I$(src)/../../../tools/p2a_ownership

KDIR ?= /lib/modules/$(shell uname -r)/build
PWD  := $(shell pwd)

ifneq ($(KERNELRELEASE),)
$(obj)/xmg_product_state.o: $(src)/../../xmg_recovery_candidate/xmg_retained_candidate.c \
	$(src)/../../xmg_recovery_candidate/xmg_retained_candidate.h \
	$(src)/../../../tools/p2a_ownership/p2c_fan_table_state.h \
	$(src)/../../../tools/p2a_ownership/p2d_fan_table_state.h \
	$(src)/../../../tools/p2a_ownership/xmg_known_fan_profiles.h
$(obj)/xmg_product_controller.o: $(src)/../xmg_product_lifecycle_core.c \
	$(src)/../xmg_product_lifecycle_core.h \
	$(src)/../../xmg_recovery_candidate/xmg_retained_candidate.h
endif

all:
	$(MAKE) -C $(KDIR) M=$(PWD) modules

clean:
	$(MAKE) -C $(KDIR) M=$(PWD) clean

.PHONY: all clean
