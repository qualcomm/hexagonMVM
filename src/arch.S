/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * Privileged instructions and registers for the Rust side of the monitor
 * (arch.rs). Rust's inline assembly is not stable on Hexagon, so each one is
 * a leaf function that follows the C calling convention: arguments in
 * r0 and r1, the result in r0 (or r1:r0).
 *
 * Every function is a section of its own, so that the linker can drop the
 * ones nothing calls.
 */

	.macro FUNC name
	.section .text.\name, "ax", @progbits
	.globl \name
	.type \name, @function
	.p2align 2
\name:
	.endm

	.macro ENDFUNC name
	.size \name, . - \name
	.endm

/* ---- Control register reads ---- */

	FUNC minivm_rd_vid
	r0 = vid
	jumpr r31
	ENDFUNC minivm_rd_vid

	FUNC minivm_rd_ipendad
	r0 = s20
	jumpr r31
	ENDFUNC minivm_rd_ipendad

	FUNC minivm_rd_htid
	r0 = htid
	jumpr r31
	ENDFUNC minivm_rd_htid

	FUNC minivm_rd_badva
	r0 = badva
	jumpr r31
	ENDFUNC minivm_rd_badva

	FUNC minivm_rd_syscfg
	r0 = syscfg
	jumpr r31
	ENDFUNC minivm_rd_syscfg

	FUNC minivm_rd_modectl
	r0 = modectl
	jumpr r31
	ENDFUNC minivm_rd_modectl

	/* u64 minivm_rd_timer(void): TIMERHI:TIMERLO */
	FUNC minivm_rd_timer
	r1:0 = s57:56
	jumpr r31
	ENDFUNC minivm_rd_timer

	FUNC minivm_rd_cfgbase
	r0 = cfgbase
	jumpr r31
	ENDFUNC minivm_rd_cfgbase

	FUNC minivm_rd_rev
	r0 = rev
	jumpr r31
	ENDFUNC minivm_rd_rev

/* ---- Control register writes ---- */

	FUNC minivm_wr_syscfg
	syscfg = r0
	isync
	jumpr r31
	ENDFUNC minivm_wr_syscfg

	FUNC minivm_wr_sgp0
	sgp0 = r0
	jumpr r31
	ENDFUNC minivm_wr_sgp0

	FUNC minivm_wr_imask
	imask = r0
	jumpr r31
	ENDFUNC minivm_wr_imask

/* ---- Locking and ordering ---- */

	FUNC minivm_k0lock
	k0lock
	jumpr r31
	ENDFUNC minivm_k0lock

	FUNC minivm_k0unlock
	k0unlock
	jumpr r31
	ENDFUNC minivm_k0unlock

	FUNC minivm_syncht
	syncht
	jumpr r31
	ENDFUNC minivm_syncht

/* ---- Caches ---- */

	FUNC minivm_ickill
	ickill
	isync
	jumpr r31
	ENDFUNC minivm_ickill

	FUNC minivm_l2kill
	l2kill
	isync
	jumpr r31
	ENDFUNC minivm_l2kill

	FUNC minivm_l2gcleaninv
	l2gcleaninv
	jumpr r31
	ENDFUNC minivm_l2gcleaninv

	FUNC minivm_dccleaninvidx
	dccleaninvidx(r0)
	jumpr r31
	ENDFUNC minivm_dccleaninvidx

	FUNC minivm_dccleanidx
	dccleanidx(r0)
	jumpr r31
	ENDFUNC minivm_dccleanidx

/* ---- Interrupts and threads ---- */

	FUNC minivm_iassignw
	iassignw(r0)
	jumpr r31
	ENDFUNC minivm_iassignw

	FUNC minivm_swi
	swi(r0)
	jumpr r31
	ENDFUNC minivm_swi

	FUNC minivm_cswi
	cswi(r0)
	jumpr r31
	ENDFUNC minivm_cswi

	FUNC minivm_ciad
	ciad(r0)
	jumpr r31
	ENDFUNC minivm_ciad

	FUNC minivm_start
	start(r0)
	jumpr r31
	ENDFUNC minivm_start

/* ---- TLB and physical memory ---- */

	FUNC minivm_tlbp
	r0 = tlbp(r0)
	jumpr r31
	ENDFUNC minivm_tlbp

	FUNC minivm_tlbinvasid
	tlbinvasid(r0)
	isync
	jumpr r31
	ENDFUNC minivm_tlbinvasid

	/* u32 minivm_phys_read32(u32 lower, u32 upper) */
	FUNC minivm_phys_read32
	r0 = memw_phys(r0, r1)
	jumpr r31
	ENDFUNC minivm_phys_read32
