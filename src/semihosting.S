/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * Semihosting console output (see semihosting.rs).
 *
 * The simulator intercepts trap0(#0) and handles it as a semihosting
 * request, with the operation in r0 and its argument in r1.
 */

	.text
	.p2align 2

	.globl semihost_write0
	.type semihost_write0, @function
semihost_write0:
	r1 = r0
	r0 = #4
	r2 = #0
	trap0(#0)
	jumpr r31
	.size semihost_write0, . - semihost_write0
