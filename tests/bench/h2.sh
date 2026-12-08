#!/bin/bash
# Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
# SPDX-License-Identifier: BSD-3-Clause-Clear
#
# Run trap_bench.c as a guest of hexagon-hypervisor, for comparison with
# `make trap-bench`, which runs it on minivm.
#
#   H2_DIR=../hexagon-hypervisor \
#   HEXAGON_TOOLS=/opt/Hexagon_SDK/6.7.0.0/tools/HEXAGON_Tools/21.0.04/Tools \
#       tests/bench/h2.sh
#
# H2_DIR is a hexagon-hypervisor checkout in which the v81 `opt` variant has
# been built (make ARCHV=81 TARGET=opt BATCH=0 build), which leaves the
# kernel, libh2 and the booter under artifacts/v81/opt/install. The
# simulator flags are the ones its own tests run with, plus --timing.
# H2K_KERNEL_NPAGES is the value its test makefiles pass the second link (it
# depends only on the kernel); override it if the kernel changes size.

set -eu

: "${H2_DIR:?set H2_DIR to a hexagon-hypervisor checkout}"
: "${HEXAGON_TOOLS:?set HEXAGON_TOOLS to the Tools directory of a Hexagon SDK toolchain}"
ARCH=${ARCH:-81}
INSTALL=$H2_DIR/artifacts/v$ARCH/opt/install
SRC=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-target/trap-bench-h2}

mkdir -p "$OUT"
CC=$HEXAGON_TOOLS/bin/hexagon-clang

"$CC" -O1 -mv$ARCH -DH2 -DARCHV=$ARCH -DCASES=${CASES:-0xffff} -I "$INSTALL/include" -c -o "$OUT/trap_bench.o" "$SRC/trap_bench.c"
"$CC" -o "$OUT/trap_bench.elf" "$OUT/trap_bench.o" \
	-Wl,--defsym=__bootvm_entry_point=hexagon_pre_main \
	-Wl,--defsym=__bootvm_entry=qdsp6_pre_main \
	-Wl,--defsym=H2K_KERNEL_NPAGES=${H2K_KERNEL_NPAGES:-0xffffffffffffc0c3} \
	-Wl,--defsym=H2K_LOAD_ADDR=0xff000000 -Wl,-e=start \
	-Wl,--section-start=.start=0x02000000 \
	-moslib=h2 -L "$INSTALL/lib" -mv$ARCH -Qunused-arguments 2>&1 |
	grep -v "is defined in both linker script and input file" || true

"$HEXAGON_TOOLS/bin/hexagon-sim" -mv$ARCH --timing --simulated_returnval --buspenalty 50 \
	--subsystem_base 0xfe28 --cosim_file "$H2_DIR/scripts/timer_v$ARCH.cfg" \
	-- "$INSTALL/bin/booter" "$OUT/trap_bench.elf" > "$OUT/trap_bench.log" 2>&1
grep -E "^(BENCH|TEST PASSED|FAIL)" "$OUT/trap_bench.log"
