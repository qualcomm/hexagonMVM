/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * Context save/restore, thread switch, and TLB insert.
 *
 * ThreadContext field offsets must match context.rs exactly.
 */

.equ CTX_r3130,    88
.equ CTX_r2928,    96
.equ CTX_r1918,   104
.equ CTX_r1716,   112
.equ CTX_usrp30,  120
.equ CTX_r0100,   128
.equ CTX_r1514,   136
.equ CTX_r1312,   144
.equ CTX_r1110,   152
.equ CTX_r0908,   160
.equ CTX_r0706,   168
.equ CTX_r0504,   176
.equ CTX_r0302,   184
.equ CTX_lc0sa0,  192
.equ CTX_gpugp,   200
.equ CTX_lc1sa1,  208
.equ CTX_m1m0,    216
.equ CTX_r2726,   224
.equ CTX_r2524,   232
.equ CTX_r2322,   240
.equ CTX_r2120,   248
.equ CTX_GELR,    256
.equ CTX_GSSR,    260
.equ CTX_GOSP,    264
.equ CTX_GBADVA,  268
.equ CTX_cs1cs0,  272
.equ CTX_SSR,      80
.equ CTX_CCR,      84
.equ CTX_ELR,      28
.equ CTX_framelimit, 280
.equ CTX_reload,   15
.equ CTX_dm0,     288

	.section .text, "ax", @progbits
	.globl minivm_context_save
	.type minivm_context_save, @function
	.p2align 2
/*
 * Save the interrupted context into the ThreadContext in r0 (SGP0 holds
 * the guest's r0, r31:30 are saved already) and set up the exception
 * stack.
 *
 * Only what the monitor can disturb, or has to look at, is saved. Every
 * virtual CPU stays on its hardware thread, and the monitor itself never
 * touches GP, UGP, M0/M1, CS0/CS1, FRAMELIMIT/FRAMEKEY, CCR or the DMA
 * state, so they keep the guest's values by themselves; they are only
 * loaded when a virtual CPU starts (minivm_context_restore_full). Control
 * registers are the slow part, one read to a packet, so each read is paired
 * with stores of registers that are free to reuse by then.
 */
minivm_context_save:
	{{
		memd(r0+#CTX_r2928) = r29:28
		memd(r0+#CTX_r2726) = r27:26
		r29:28 = c1:0			// lc0:sa0
	}}
	{{
		memd(r0+#CTX_r2524) = r25:24
		memd(r0+#CTX_r2322) = r23:22
		r27:26 = c3:2			// lc1:sa1
	}}
	{{
		memd(r0+#CTX_r2120) = r21:20
		memd(r0+#CTX_r1918) = r19:18
		r25 = usr
	}}
	{{
		memd(r0+#CTX_r1716) = r17:16
		memd(r0+#CTX_r1514) = r15:14
		r24 = p3:0
	}}
	{{
		memd(r0+#CTX_r1312) = r13:12
		memd(r0+#CTX_r1110) = r11:10
		r23:22 = s7:6			// ccr:ssr
	}}
	{{
		memd(r0+#CTX_r0908) = r9:8
		memd(r0+#CTX_r0706) = r7:6
		r21:20 = g1:0			// gelr, gssr
	}}
	{{
		memd(r0+#CTX_r0504) = r5:4
		memd(r0+#CTX_r0302) = r3:2
		r19:18 = g3:2			// gosp, gbadva
		r7 = r0
	}}
	{{
		memd(r7+#CTX_usrp30) = r25:24
		memd(r7+#CTX_lc0sa0) = r29:28
		r2 = elr
	}}
	{{
		memd(r7+#CTX_lc1sa1) = r27:26
		memd(r7+#CTX_GELR) = r21:20
		r28 = htid
	}}
	{{
		memd(r7+#CTX_GOSP) = r19:18
		r4 = memw(r7+#CTX_SSR)
		r28 = asl(r28, #15)
	}}
	/* Preserve SSR.UM (bit 16) from the old context: the bit tracks the
	   guest's virtual user mode, and an exception does not keep it. */
	{{
		memw(r7+#CTX_ELR) = r2
		r4 = extractu(r4, #1, #16)
		// Run handlers on this hthread's dedicated exception stack.
		r29 = add(r28, ##minivm_exc_stacks + EXC_STACK_SIZE)
	}}
	{{
		r22 = insert(r4, #1, #16)
	}}
	{{
		memd(r7+#CTX_SSR) = r23:22
		crswap(r0, sgp0)
		r30 = #0
	}}
	{{
		memd(r7+#CTX_r0100) = r1:0
		jumpr r31
	}}
	.size minivm_context_save, . - minivm_context_save

	.equ EXC_STACK_SIZE, 32768
	.if EXC_STACK_SIZE != (1 << 15)
	.error "minivm_context_save shifts by log2(EXC_STACK_SIZE)"
	.endif
	.equ NUM_EXC_STACKS, 16

	.section .bss
	.p2align 3
	.globl minivm_exc_stacks
	.type minivm_exc_stacks, @object
minivm_exc_stacks:
	.space EXC_STACK_SIZE * NUM_EXC_STACKS
	.size minivm_exc_stacks, EXC_STACK_SIZE * NUM_EXC_STACKS

	.section .text, "ax", @progbits

	.globl minivm_context_restore_rte
	.type minivm_context_restore_rte, @function
	.p2align 2
/*
 * Resume the context SGP0 points at. Loads are issued a packet or two
 * ahead of the control register writes that use them, one write to a
 * packet; the guest's own registers are loaded as the temporaries free up.
 * SGP0 stays the context pointer, and r7, the base register, is loaded
 * last.
 *
 * A context that has never run, or has been restarted, also needs the
 * registers minivm_context_save leaves alone (ThreadContext.reload).
 */
minivm_context_restore_rte:
	{{
		r7 = sgp0
	}}
	{{
		r9 = memub(r7+#CTX_reload)
		r13 = memw(r7+#CTX_SSR)
	}}
	{{
		r15 = memw(r7+#CTX_ELR)
		r17:16 = memd(r7+#CTX_lc0sa0)
	}}
	{{
		p0 = cmp.eq(r9, #0)
		if (!p0.new) jump:nt .Lrestore_full
		r19:18 = memd(r7+#CTX_lc1sa1)
	}}
	{{
		ssr = r13
		r21:20 = memd(r7+#CTX_usrp30)
		r3:2 = memd(r7+#CTX_GELR)
	}}
	{{
		elr = r15
		r5:4 = memd(r7+#CTX_GOSP)
		r11:10 = memd(r7+#CTX_r1110)
	}}
	{{
		c1:0 = r17:16
		r13:12 = memd(r7+#CTX_r1312)
		r15:14 = memd(r7+#CTX_r1514)
	}}
	{{
		c3:2 = r19:18
		r17:16 = memd(r7+#CTX_r1716)
		r19:18 = memd(r7+#CTX_r1918)
	}}
	{{
		p3:0 = r20
		r27:26 = memd(r7+#CTX_r2726)
		r25:24 = memd(r7+#CTX_r2524)
	}}
	{{
		usr = r21
		r21:20 = memd(r7+#CTX_r2120)
		r23:22 = memd(r7+#CTX_r2322)
	}}
	{{
		g1:0 = r3:2
		r3:2 = memd(r7+#CTX_r0302)
		r29:28 = memd(r7+#CTX_r2928)
	}}
	{{
		g3:2 = r5:4
		r5:4 = memd(r7+#CTX_r0504)
		r31:30 = memd(r7+#CTX_r3130)
	}}
	{{
		r9:8 = memd(r7+#CTX_r0908)
		r1:0 = memd(r7+#CTX_r0100)
	}}
	{{
		r7:6 = memd(r7+#CTX_r0706)
	}}
	{{
		rte
	}}
	.size minivm_context_restore_rte, . - minivm_context_restore_rte

/*
 * First run of a virtual CPU: load the registers the monitor otherwise
 * leaves to the hardware thread, then resume as usual.
 */
.Lrestore_full:
	{{
		r3:2 = memd(r7+#CTX_cs1cs0)
		r5:4 = memd(r7+#CTX_framelimit)
	}}
	{{
		r9 = memw(r7+#CTX_CCR)
		r11 = memw(r7+#CTX_dm0)
	}}
	{{
		c13:12 = r3:2
		r13:12 = memd(r7+#CTX_gpugp)
		r15:14 = memd(r7+#CTX_m1m0)
	}}
	{{
		c17:16 = r5:4
		memb(r7+#CTX_reload) = #0
	}}
	{{
		ccr = r9
	}}
	{{
		dmresume(r11)
	}}
	{{
		c11:10 = r13:12
	}}
	{{
		c7:6 = r15:14
		jump minivm_context_restore_rte
	}}

	.globl minivm_tlb_insert
	.type minivm_tlb_insert, @function
	.p2align 2
minivm_tlb_insert:
	{{ tlbw(r1:0, r2) }}
	isync
	jumpr r31
	.size minivm_tlb_insert, . - minivm_tlb_insert
