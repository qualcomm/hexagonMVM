# Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
# SPDX-License-Identifier: BSD-3-Clause-Clear
#
# Makefile for building minivm and running its tests on QEMU.

CLANG     ?= clang
OBJCOPY   ?= llvm-objcopy
QEMU      ?= qemu-system-hexagon
PYTHON    ?= python3
MINIVM    ?= target/hexagon-unknown-none-elf/release/minivm
BUILD_DIR := target/guest-tests

CARGO_BUILD := cargo build -Zbuild-std=core,alloc \
	-Zbuild-std-features=compiler-builtins-mem

# Allow the Rust linker to be overridden via CC (used in CI with a cross clang).
# When CC is not set, .cargo/config.toml supplies the linker.
ifneq ($(origin CC),default)
export CARGO_TARGET_HEXAGON_UNKNOWN_NONE_ELF_LINKER := $(CC)
endif

GUEST_TESTS := first test_vmversion test_interrupts test_processors test_mmu
# C guests that check the HVM interface operation by operation.
HVM_TESTS := hvm_funcs hvm_intop hvm_smp hvm_mmu hvm_varadix hvm_timer
HVM_RUNTIME := tests/hvm/crt.S tests/hvm/lib.c
# Guests bring their own startup code and linker script; newer CodeLinaro
# toolchains ship a hexagon.cfg that would add picolibc's.
GUEST_CFLAGS := --no-default-config --target=hexagon -mcpu=hexagonv73 -nostdlib \
	-fuse-ld=lld -T tests/guest.ld

.PHONY: minivm minivm-debug guest-tests sim-guest-tests linux-boot \
	clean-guest-tests deps check unit-tests trap-bench

minivm:
	$(if $(MINIVM_LOAD_ADDR),MINIVM_LOAD_ADDR=$(MINIVM_LOAD_ADDR)) \
		$(CARGO_BUILD) --release

minivm-debug:
	$(if $(MINIVM_LOAD_ADDR),MINIVM_LOAD_ADDR=$(MINIVM_LOAD_ADDR)) \
		$(CARGO_BUILD)

guest-tests: $(addprefix $(BUILD_DIR)/, $(addsuffix .pass, $(GUEST_TESTS) $(HVM_TESTS) multi_guest))
	@echo "All guest tests passed."

$(BUILD_DIR):
	mkdir -p $(BUILD_DIR)

$(BUILD_DIR)/%.elf: tests/%.S hexagon_vm.h tests/guest.ld | $(BUILD_DIR)
	$(CLANG) $(GUEST_CFLAGS) -I. -o $@ $<

$(BUILD_DIR)/%.elf: tests/hvm/%.c $(HVM_RUNTIME) tests/hvm/hvm.h tests/guest.ld | $(BUILD_DIR)
	$(CLANG) $(GUEST_CFLAGS) -ffreestanding -fno-builtin -O1 -G0 \
		-o $@ $(HVM_RUNTIME) $<

$(BUILD_DIR)/%.bin: $(BUILD_DIR)/%.elf
	$(OBJCOPY) -O binary $< $@

.PRECIOUS: $(BUILD_DIR)/%.elf $(BUILD_DIR)/%.bin $(BUILD_DIR)/%.sim.elf

# Two guests at once, side by side: tests/mg_guest.S built for each, at its
# own address, and a device tree (tests/multi_guest.dts) that gives each its
# own threads, memory and interrupt line. Guest B waits a good while before
# it reports, to outlive guest A.
DTC ?= dtc
MG_COMMON := -I.
$(BUILD_DIR)/mg_a.elf: tests/mg_guest.S hexagon_vm.h tests/guest.ld | $(BUILD_DIR)
	$(CLANG) $(GUEST_CFLAGS) $(MG_COMMON) -DPASS_STR='"PASS A\n"' -DFAIL_STR='"FAIL A\n"' \
		-DMY_VMIDX=2 -DMY_BASE=0xa0000000 -DOTHER_BASE=0xb0000000 -DOTHER_VMIDX=3 \
		-DMY_INT=72 -DOTHER_INT=73 -DDELAY=1 -o $@ $<
$(BUILD_DIR)/mg_b.elf: tests/mg_guest.S hexagon_vm.h tests/guest.ld | $(BUILD_DIR)
	$(CLANG) $(GUEST_CFLAGS) -Wl,--defsym=GUEST_BASE_ADDR=0xb0000000 -I. \
		-DPASS_STR='"PASS B\n"' -DFAIL_STR='"FAIL B\n"' \
		-DMY_VMIDX=3 -DMY_BASE=0xb0000000 -DOTHER_BASE=0xa0000000 -DOTHER_VMIDX=2 \
		-DMY_INT=73 -DOTHER_INT=72 -DDELAY=30000000 -o $@ $<
$(BUILD_DIR)/multi_guest.dtb: tests/multi_guest.dts | $(BUILD_DIR)
	$(DTC) -q -I dts -O dtb -o $@ $<
$(BUILD_DIR)/multi_guest.pass: $(BUILD_DIR)/mg_a.bin $(BUILD_DIR)/mg_b.bin \
		$(BUILD_DIR)/multi_guest.dtb $(MINIVM)
	@echo "  TEST multi_guest"
	@timeout 120 $(QEMU) -M virt -bios none -nographic \
		-dtb $(BUILD_DIR)/multi_guest.dtb \
		-kernel $(MINIVM) \
		-device "loader,addr=0xa0000000,file=$(BUILD_DIR)/mg_a.bin" \
		-device "loader,addr=0xb0000000,file=$(BUILD_DIR)/mg_b.bin" \
		< /dev/null > $(BUILD_DIR)/multi_guest.log 2>&1; rc=$$?; \
	if [ $$rc = 0 ] && grep -q "^PASS A" $(BUILD_DIR)/multi_guest.log \
		&& grep -q "^PASS B" $(BUILD_DIR)/multi_guest.log \
		&& ! grep -q "FAIL" $(BUILD_DIR)/multi_guest.log; then \
		echo "  PASS multi_guest"; \
		touch $@; \
	else \
		echo "  FAIL multi_guest (status $$rc; see $(BUILD_DIR)/multi_guest.log)"; \
		exit 1; \
	fi

# Run a single test: minivm as the machine's kernel, the guest loaded where
# minivm looks for one when there is no device tree to say otherwise.
# `-bios none` keeps QEMU from loading its bundled firmware. `timeout` runs
# QEMU in a background process group, where taking over a terminal on stdin
# would stop it, so stdin is /dev/null.
$(BUILD_DIR)/%.pass: $(BUILD_DIR)/%.bin $(MINIVM)
	@echo "  TEST $*"
	@timeout 120 $(QEMU) -M virt -bios none -nographic \
		-kernel $(MINIVM) \
		-device "loader,addr=0xa0000000,file=$<" \
		< /dev/null > $(BUILD_DIR)/$*.log 2>&1; rc=$$?; \
	if [ $$rc = 0 ] && grep -q "^PASS" $(BUILD_DIR)/$*.log; then \
		echo "  PASS $*"; \
		touch $@; \
	else \
		echo "  FAIL $* (status $$rc; see $(BUILD_DIR)/$*.log)"; \
		exit 1; \
	fi

# The same guest tests on hexagon-sim, the reference simulator. It loads one
# ELF, so each guest is added to a copy of minivm as an extra segment. The
# simulator's semihosting reads memory through the MMU only with
# --v2p_translation. HEXAGON_TOOLS is the Tools directory of a Hexagon SDK
# toolchain.
HEXAGON_TOOLS ?= /opt/Hexagon_SDK/6.4.0.2/tools/HEXAGON_Tools/19.0.04/Tools
HEXAGON_SIM   ?= $(HEXAGON_TOOLS)/bin/hexagon-sim
SIM_FLAGS     := -mv68 --simulated_returnval --v2p_translation 1 \
	--subsystem_base 0xfe28 --cosim_file $(BUILD_DIR)/q6ss.cfg
# Not test_mmu: it prints PASS or FAIL from user mode, out of a page the
# simulator's semihosting cannot translate, so nothing shows which it was.
SIM_GUEST_TESTS := first test_vmversion test_interrupts test_processors \
	$(HVM_TESTS)

sim-guest-tests: $(addprefix $(BUILD_DIR)/, $(addsuffix .simpass, $(SIM_GUEST_TESTS)))
	@echo "All guest tests passed on hexagon-sim."

$(BUILD_DIR)/q6ss.cfg: | $(BUILD_DIR)
	printf '%s\n' \
		"$(HEXAGON_TOOLS)/lib/iss/qtimer.so --csr_base=0xfe280000 --irq_p=2 --freq=19200000 --cnttid=0x01" \
		"$(HEXAGON_TOOLS)/lib/iss/l2vic.so 32 0xfe290000" > $@

$(BUILD_DIR)/%.sim.elf: $(BUILD_DIR)/%.bin $(MINIVM)
	$(PYTHON) scripts/add_segment.py $(MINIVM) $< 0xa0000000 $@

$(BUILD_DIR)/%.simpass: $(BUILD_DIR)/%.sim.elf $(BUILD_DIR)/q6ss.cfg
	@echo "  SIM  $*"
	@timeout 900 script -qfec "$(HEXAGON_SIM) $(SIM_FLAGS) $<" /dev/null \
		< /dev/null > $(BUILD_DIR)/$*.sim.log 2>&1; rc=$$?; \
	if [ $$rc = 0 ] && grep -q "^PASS" $(BUILD_DIR)/$*.sim.log; then \
		echo "  PASS $*"; \
		touch $@; \
	else \
		echo "  FAIL $* (status $$rc, see $(BUILD_DIR)/$*.sim.log)"; \
		exit 1; \
	fi

# Trap latency: tests/bench/trap_bench.c, a guest that times each virtual
# instruction on the core's pcycle counter, on hexagon-sim's cycle-accurate
# --timing mode. The guest reads the counter itself, so minivm is built with
# the guest-counters feature (apart from the normal build, in its own target
# directory). tests/bench/h2.sh runs the same guest on hexagon-hypervisor.
TRAP_BENCH_DIR     := target/trap-bench
TRAP_BENCH_MINIVM  := $(TRAP_BENCH_DIR)/hexagon-unknown-none-elf/release/minivm
TRAP_BENCH_ARCH    ?= v81
TRAP_BENCH_SIM     := $(HEXAGON_SIM) -m$(TRAP_BENCH_ARCH) --timing --simulated_returnval \
	--buspenalty 50 --v2p_translation 1 --subsystem_base 0xfe28 \
	--cosim_file $(BUILD_DIR)/q6ss.cfg

$(BUILD_DIR)/trap_bench.elf: tests/bench/trap_bench.c $(HVM_RUNTIME) tests/hvm/hvm.h tests/guest.ld | $(BUILD_DIR)
	$(CLANG) $(GUEST_CFLAGS) -ffreestanding -fno-builtin -O1 -G0 \
		-o $@ $(HVM_RUNTIME) $<

trap-bench: $(BUILD_DIR)/trap_bench.bin $(BUILD_DIR)/q6ss.cfg
	$(CARGO_BUILD) --release --features guest-counters --target-dir $(TRAP_BENCH_DIR)
	$(PYTHON) scripts/add_segment.py $(TRAP_BENCH_MINIVM) $< 0xa0000000 \
		$(BUILD_DIR)/trap_bench.sim.elf
	@script -qfec "$(TRAP_BENCH_SIM) $(BUILD_DIR)/trap_bench.sim.elf" /dev/null \
		< /dev/null > $(BUILD_DIR)/trap_bench.log 2>&1; \
	grep -E "^(BENCH|PASS|FAIL)" $(BUILD_DIR)/trap_bench.log

# Boot Linux on the QCS6490 CDSP machine with minivm as firmware, log in on
# the console, check the CPU count and power off. KERNEL and INITRD are the
# `vmlinux` and `initrd` of the Hexagon Linux howto.
linux-boot: $(MINIVM)
	@test -n "$(KERNEL)" -a -n "$(INITRD)" || \
		{ echo "usage: make linux-boot KERNEL=vmlinux INITRD=initrd"; exit 2; }
	$(PYTHON) tests/linux_boot.py --qemu $(QEMU) --minivm $(MINIVM) \
		--kernel $(KERNEL) --initrd $(INITRD) $(LINUX_BOOT_ARGS)

# Everything CI runs, using only prebuilt downloads (scripts/fetch-deps.sh):
# the CodeLinaro toolchain supplies the linker, clang and QEMU, and the
# howto's kernel and initramfs are booted. Needs curl, zstd, python3 and
# the Rust toolchain from rust-toolchain.toml.
DEPS     ?= .deps
DEPS_BIN := $(abspath $(DEPS))/clang+llvm-23.1.2-cross-hexagon-unknown-linux-musl/x86_64-ubuntu-22.04/bin
LINUX_BOOT_REPEAT ?= 2

deps:
	scripts/fetch-deps.sh $(DEPS)

check: deps unit-tests
	$(MAKE) clean-guest-tests
	PATH="$(DEPS_BIN):$$PATH" $(MAKE) minivm
	PATH="$(DEPS_BIN):$$PATH" $(MAKE) guest-tests \
		CLANG=clang OBJCOPY=llvm-objcopy QEMU=qemu-system-hexagon
	PATH="$(DEPS_BIN):$$PATH" $(MAKE) linux-boot QEMU=qemu-system-hexagon \
		KERNEL=$(DEPS)/vmlinux INITRD=$(DEPS)/initrd \
		LINUX_BOOT_ARGS="--repeat $(LINUX_BOOT_REPEAT) --log target/linux-boot.log"
	@echo "All checks passed."

# Host-side unit tests of the library crates.
unit-tests:
	cargo test --workspace --exclude minivm --exclude minivm-guest-tests \
		--target x86_64-unknown-linux-gnu

clean-guest-tests:
	rm -rf $(BUILD_DIR)
