/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * Exception vector table, startup code and the idle loop.
 *
 * The vector table is the first 32 words of the image: the core jumps to
 * EVB + 4*event, and events 16..31 are the sixteen core interrupts.
 *
 * Every hardware thread arrives at the reset vector:
 *
 *   - The boot thread is entered by the machine at the image's physical
 *     address with the MMU off and the FDT pointer in r1:r0. It wires the
 *     monitor's mapping, turns the MMU on and continues at the link address.
 *
 *   - Every other thread is started later by `start`, which resets it to
 *     EVB. By then EVB holds the link address and the MMU is on (SYSCFG is
 *     shared by all threads), which is how the two cases are told apart.
 *
 * Wired TLB entries (see `tlb` in mon.rs for the rest):
 *   [0] the monitor image, 1M at MINIVM_LINK_ADDR
 *   [1] the boot thread's identity mapping, removed once it runs at the
 *       link address
 */

	.equ BOOT_STACK_SIZE, 16384
	.equ SYSCFG_ID, 0x6		/* L1 instruction and data caches */
	.equ MAX_HTHREADS, 16
	.equ SSR_CE, 1 << 23		/* UPCYCLE and UTIMER readable */
	.equ SSR_PE, 1 << 24		/* PMU readable */

/*
 * ThreadContext offsets and bits the fast paths use; they must match
 * context.rs (see also context.S).
 */
	.equ CTX_VMSTATUS, 12		/* u8: VMWORK, IE, ... */
	.equ CTX_ID, 16
	.equ CTX_GEVB, 52
	.equ CTX_r0706, 168
	.equ CTX_r0504, 176
	.equ CTX_r0302, 184
	.equ VMSTATUS_VMWORK_BIT, 0
	.equ VMSTATUS_IE_BIT, 7
	.equ SSR_UM_BIT, 16
	.equ SSR_GM_BIT, 19
	.equ GSSR_UM_BIT, 31
	.equ GSSR_IE_BIT, 30
	.equ VM_VERSION, 0x800
	.equ GEVB_TRAP0, 20

	.section .bss
	.p2align 3
	.globl minivm_boot_stacks
	.type minivm_boot_stacks, @object
minivm_boot_stacks:
	.space BOOT_STACK_SIZE * MAX_HTHREADS
	.size minivm_boot_stacks, BOOT_STACK_SIZE * MAX_HTHREADS

	/* Receives the registers of whatever traps before a thread has a
	   context of its own (semihosting during early boot). */
	.globl minivm_boot_ctx
	.type minivm_boot_ctx, @object
minivm_boot_ctx:
	.space 320 * MAX_HTHREADS
	.size minivm_boot_ctx, 320 * MAX_HTHREADS

/*
 * Save the interrupted context into the ThreadContext SGP0 points at,
 * switch to this thread's exception stack and call a Rust handler with
 * that context in r0. The handler picks what runs next by leaving SGP0
 * pointing at it.
 */
	.macro EVENT handler
	crswap(r0, sgp0)
	memd(r0+#88) = r31:30
	call minivm_context_save
	r0 = sgp0
	call \handler
	jump minivm_context_restore_rte
	.endm

	.section .start, "ax", @progbits
	.globl _start
	.type _start, @function
	.p2align 12
_start:
	jump .Lreset			/*  0: reset */
	jump .Lunexpected		/*  1: NMI */
	jump .Lerror			/*  2: error */
	jump .Lunexpected		/*  3 */
	jump .Ltlbmiss			/*  4: TLB miss, execute */
	jump .Lunexpected		/*  5 */
	jump .Ltlbmiss			/*  6: TLB miss, read/write */
	jump .Lunexpected		/*  7 */
	jump .Ltrap0			/*  8: trap0 */
	jump .Ltrap1			/*  9: trap1 */
	jump .Lunexpected		/* 10 */
	jump .Lunexpected		/* 11 */
	jump .Lunexpected		/* 12 */
	jump .Lunexpected		/* 13 */
	jump .Lunexpected		/* 14 */
	jump .Lunexpected		/* 15 */
	.rept 16
	jump .Linterrupt		/* 16..31: core interrupts */
	.endr

/*
 * The fast paths, for the events that are taken most often: the simple
 * virtual instructions (trap1) and a guest's trap0, which the monitor
 * only forwards as an event. They avoid saving and restoring the whole
 * context, and take care of the cases that are always simple. Whatever is
 * not simple is handed to the general path, before anything has been
 * changed, so it behaves as if the fast path were not there.
 *
 * Protocol. A fast path is entered with the guest's r0 in SGP0 and the
 * ThreadContext in r0, as the EVENT macro leaves them. It spills the
 * registers it uses into their slots in the ThreadContext (r2-r4 always,
 * r5-r7 if it wants them), puts SSR in r2 and the guest's predicates in
 * r4, and leaves through .Lfast_exit (or .Lfast_exit567) with SGP0 holding
 * the guest's new r0. To give up it restores r5-r7 if it spilled them and
 * jumps to .Lslow_trap1 or .Lslow_trap0, which restore the rest.
 *
 * The state a fast path changes is the guest's own (registers, GELR..GBADVA,
 * ELR, SSR, the event vector) and its interrupt enable. The enable is a
 * bit in the byte other threads set VMWORK in, so it is only changed with
 * the monitor lock held (k0lock), and turning interrupts on takes the lock
 * to look at VMWORK in the same breath: work for this CPU is left to the
 * general path, which also delivers it.
 *
 * Mind the packets: everything in one reads the registers as they were
 * before it, predicates read through p3:0 included.
 */
.Ltrap0:
	{
		crswap(r0, sgp0)
	}
	{
		memd(r0+#CTX_r0302) = r3:2
		memw(r0+#CTX_r0504) = r4
		r2 = ssr
	}
	{
		memd(r0+#CTX_r0706) = r7:6
		memw(r0+#CTX_r0504+4) = r5
		r3 = and(r2, #0xff)
		r4 = p3:0
	}
	{
		r5 = memw(r0+#CTX_GEVB)
		r6 = memw(r0+#CTX_ID)
		p1 = cmp.eq(r3, #31)
		p3 = tstbit(r2, #SSR_GM_BIT)
	}
	{
		p0 = cmp.eq(r5, #0)
		p2 = cmp.eq(r6, #0)
		r7 = memub(r0+#CTX_VMSTATUS)
	}
	{
		p0 = or(p0, or(p1, p2))
		r6 = elr
	}
	{
		if (p0) jump .Lslow_trap0
		r5 = add(r5, #GEVB_TRAP0)
		p2 = tstbit(r7, #VMSTATUS_IE_BIT)
	}
	/*
	 * Deliver the event (Cpu::vm_event) here. r3 is the cause, r5 the
	 * vector, r6 the return address; p3 is set if the guest was in kernel
	 * mode and p2 if its interrupts were on. GBADVA is 0 for a trap0.
	 */
	{
		elr = r5
		r5 = #0
		r7 = r3
		if (p3) jump .Lt0_kernel
	}
	/* From user mode: switch to the guest kernel's stack and mode. */
	{
		g3 = r5
		r7 = setbit(r7, #GSSR_UM_BIT)
	}
	{
		r5 = g2
		r2 = setbit(r2, #SSR_GM_BIT)
	}
	{
		g2 = r29
		r29 = r5
		jump .Lt0_ie
	}
.Lt0_kernel:
	{
		g3 = r5
	}
.Lt0_ie:
	{
		if (!p2) jump .Lt0_done
	}
	/* Its interrupts were on: now they are off. */
	{
		k0lock
	}
	{
		r5 = memub(r0+#CTX_VMSTATUS)
		r7 = setbit(r7, #GSSR_IE_BIT)
	}
	{
		r5 = clrbit(r5, #VMSTATUS_IE_BIT)
	}
	{
		memb(r0+#CTX_VMSTATUS) = r5
	}
	{
		k0unlock
	}
.Lt0_done:
	{
		g1:0 = r7:6
		jump .Lfast_exit567
	}

/* Not a case for the fast path: undo it and go through Rust. */
.Lslow_trap0:
	{
		p3:0 = r4
		r4 = memw(r0+#CTX_r0504)
		r5 = memw(r0+#CTX_r0504+4)
	}
	{
		r3:2 = memd(r0+#CTX_r0302)
		r7:6 = memd(r0+#CTX_r0706)
	}
	{
		memd(r0+#88) = r31:30
		call minivm_context_save
	}
	r0 = sgp0
	call minivm_trap0
	jump minivm_context_restore_rte


/*
 * trap1: the virtual instructions. The hot, simple ones are handled by the
 * code above and below with a handful of registers, no call into the
 * monitor proper and, unless they change the guest's interrupt enable,
 * without the monitor lock. Everything else (and anything unusual about
 * one of those) takes the general path through minivm_trap1.
 */
.Ltrap1:
	{
		crswap(r0, sgp0)
	}
	{
		memd(r0+#CTX_r0302) = r3:2
		memw(r0+#CTX_r0504) = r4
		r2 = ssr
	}
	{
		r3 = and(r2, #0xff)
		r4 = p3:0
	}
	{
		r3 = add(##.Lfast_trap1_tab, asl(r3, #2))
		p0 = tstbit(r2, #SSR_GM_BIT)
	}
	{
		if (p0) jumpr r3
	}

/* Not (or no longer) a fast case: save everything and go to Rust. */
.Lslow_trap1:
	{
		p3:0 = r4
		r4 = memw(r0+#CTX_r0504)
	}
	{
		r3:2 = memd(r0+#CTX_r0302)
		memd(r0+#88) = r31:30
		call minivm_context_save
	}
	r0 = sgp0
	call minivm_trap1
	jump minivm_context_restore_rte

/* Return to the guest: SGP0 is its r0, r2 the entry SSR, r4 its predicates. */
.Lfast_exit:
	{
		r2 = setbit(r2, #SSR_UM_BIT)
		p3:0 = r4
		r4 = memw(r0+#CTX_r0504)
	}
	{
		ssr = r2
		r3:2 = memd(r0+#CTX_r0302)
	}
	{
		crswap(r0, sgp0)
		rte
	}

/* The same, for a handler that spilled r5-r7 as well. */
.Lfast_exit567:
	{
		r2 = setbit(r2, #SSR_UM_BIT)
		p3:0 = r4
		r4 = memw(r0+#CTX_r0504)
		r5 = memw(r0+#CTX_r0504+4)
	}
	{
		ssr = r2
		r3:2 = memd(r0+#CTX_r0302)
		r7:6 = memd(r0+#CTX_r0706)
	}
	{
		crswap(r0, sgp0)
		rte
	}

/* vmversion */
.Lft1_version:
	{
		r3 = ##VM_VERSION
	}
	{
		sgp0 = r3
		jump .Lfast_exit
	}

/* vmgetie */
.Lft1_getie:
	{
		r3 = memub(r0+#CTX_VMSTATUS)
	}
	{
		r3 = extractu(r3, #1, #VMSTATUS_IE_BIT)
	}
	{
		sgp0 = r3
		jump .Lfast_exit
	}

/* vmvpid */
.Lft1_vpid:
	{
		r3 = memw(r0+#CTX_ID)
	}
	{
		sgp0 = r3
		jump .Lfast_exit
	}

/*
 * vmsetie. r3 is the new state, r6 the old one. Turning interrupts off
 * cannot lose a wake-up, but turning them on must not race with someone
 * posting an interrupt to this CPU: both look at each other's flag under
 * the monitor lock. If work is flagged, the general path takes it.
 */
.Lft1_setie:
	{
		memd(r0+#CTX_r0706) = r7:6
		memw(r0+#CTX_r0504+4) = r5
		r3 = sgp0
	}
	{
		r5 = memub(r0+#CTX_VMSTATUS)
	}
	{
		r3 = and(r3, #1)
		r6 = extractu(r5, #1, #VMSTATUS_IE_BIT)
	}
	{
		p0 = cmp.eq(r3, r6)
		if (p0.new) jump:nt .Lft1_setie_same
		p1 = cmp.eq(r3, #1)
	}
	{
		k0lock
	}
	{
		r5 = memub(r0+#CTX_VMSTATUS)
	}
	{
		p0 = tstbit(r5, #VMSTATUS_VMWORK_BIT)
		r7 = r5
	}
	{
		p0 = and(p0, p1)
	}
	{
		if (p0) jump .Lft1_setie_bail
		r5 = insert(r3, #1, #VMSTATUS_IE_BIT)
	}
	{
		memb(r0+#CTX_VMSTATUS) = r5
	}
	{
		k0unlock
	}
.Lft1_setie_same:
	{
		sgp0 = r6
		jump .Lfast_exit567
	}
.Lft1_setie_bail:
	{
		k0unlock
	}
	{
		r7:6 = memd(r0+#CTX_r0706)
		r5 = memw(r0+#CTX_r0504+4)
		jump .Lslow_trap1
	}

/*
 * vmrte: back from an event. The guest's GSSR says whether to return to
 * user mode (switching stacks) and whether to turn its interrupts on, which
 * as for vmsetie is left to the general path if work is flagged.
 */
.Lft1_rte:
	{
		memd(r0+#CTX_r0706) = r7:6
		memw(r0+#CTX_r0504+4) = r5
		r3 = g1
	}
	{
		p1 = tstbit(r3, #GSSR_IE_BIT)
		p2 = tstbit(r3, #GSSR_UM_BIT)
	}
	{
		r6 = g0
		if (p1) jump .Lft1_rte_ie
	}
.Lft1_rte_go:
	{
		elr = r6
		if (!p2) jump .Lft1_rte_kernel
	}
	{
		r5 = g2
		r2 = clrbit(r2, #SSR_GM_BIT)
	}
	{
		g2 = r29
		r29 = r5
	}
.Lft1_rte_kernel:
	{
		jump .Lfast_exit567
	}
.Lft1_rte_ie:
	{
		k0lock
	}
	{
		r5 = memub(r0+#CTX_VMSTATUS)
	}
	{
		p0 = tstbit(r5, #VMSTATUS_IE_BIT)
		p3 = tstbit(r5, #VMSTATUS_VMWORK_BIT)
	}
	{
		if (p0) jump .Lft1_rte_unlock
	}
	{
		if (p3) jump .Lft1_setie_bail
		r5 = setbit(r5, #VMSTATUS_IE_BIT)
	}
	{
		memb(r0+#CTX_VMSTATUS) = r5
	}
.Lft1_rte_unlock:
	{
		k0unlock
	}
	{
		jump .Lft1_rte_go
	}

/* vmsetvec: the event vector is the argument; returns 0. */
.Lft1_setvec:
	{
		r3 = sgp0
	}
	{
		memw(r0+#CTX_GEVB) = r3
		r3 = #0
	}
	{
		sgp0 = r3
		jump .Lfast_exit
	}

/* vmyield (every virtual CPU has a hardware thread to itself) and
   vmpmuconfig: just return 0. */
.Lft1_zero:
	{
		r3 = #0
	}
	{
		sgp0 = r3
		jump .Lfast_exit
	}

/* vmgetregs: GELR, GSSR, GOSP and GBADVA come back in r0-r3. r1 is the
   guest's own again; r2 and r3 are what .Lfast_exit reloads, so they are
   stored where it finds them (r2 itself holds the entry SSR until then). */
.Lft1_getregs:
	{
		memd(r0+#CTX_r0706) = r7:6
		r1 = g1
	}
	{
		r7:6 = g3:2
	}
	{
		memd(r0+#CTX_r0302) = r7:6
		r3 = g0
	}
	{
		sgp0 = r3
		r7:6 = memd(r0+#CTX_r0706)
		jump .Lfast_exit
	}

/* vmsetregs: r0-r3 become GELR, GSSR, GOSP and GBADVA. The guest's r0 is
   already where the result of a call that returns nothing would leave it. */
.Lft1_setregs:
	{
		memd(r0+#CTX_r0706) = r7:6
		r6 = sgp0
	}
	{
		r7:6 = combine(r1, r6)
	}
	{
		g1:0 = r7:6
		r7:6 = memd(r0+#CTX_r0302)
	}
	{
		g3:2 = r7:6
		r7:6 = memd(r0+#CTX_r0706)
		jump .Lfast_exit
	}

	.p2align 2
.Lfast_trap1_tab:
	.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
	.if \n == 0
	jump .Lft1_version
	.elseif \n == 1
	jump .Lft1_rte
	.elseif \n == 2
	jump .Lft1_setvec
	.elseif \n == 17 || \n == 25
	jump .Lft1_zero
	.elseif \n == 21
	jump .Lft1_setregs
	.elseif \n == 22
	jump .Lft1_getregs
	.elseif \n == 3
	jump .Lft1_setie
	.elseif \n == 4
	jump .Lft1_getie
	.elseif \n == 20
	jump .Lft1_vpid
	.else
	jump .Lslow_trap1
	.endif
	.endr
	.rept 224
	jump .Lslow_trap1
	.endr
.Lerror:
	EVENT minivm_error
.Ltlbmiss:
	EVENT minivm_tlbmiss
.Linterrupt:
	EVENT minivm_interrupt
.Lunexpected:
	EVENT minivm_unexpected

.Lreset:
	r2 = syscfg
	p0 = tstbit(r2, #0)
	if (p0) jump .Lsecondary

	/*
	 * Boot thread: MMU off, running at the load address. Nothing below
	 * may use an absolute address until the jump to .Lvirtual.
	 */
	r17:16 = combine(r1, r0)
	r18 = add(pc, ##_start@PCREL)

	/* Out of exception mode: hexagon-sim, for one, enters with SSR.EX
	   set, and the boot path traps (semihosting). CE and PE: without
	   them UTIMER and the PMU read zero. */
	r2 = ##(SSR_CE | SSR_PE)
	ssr = r2
	isync

	/*
	 * Preserve each cache the loader left on, because it may hold the
	 * loader's writes. Invalidate each one it left off before enabling or
	 * sizing it; its contents are undefined. Handle the caches independently:
	 * loaders need not leave them in the same state.
	 */
	r2 = syscfg
	p0 = tstbit(r2, #1)		/* I */
	if (p0) jump .Licache_done
	jump .Licache_kill
	.p2align 5
.Licache_kill:
	ickill
	r2 = setbit(r2, #1)
.Licache_done:
	p0 = tstbit(r2, #2)		/* D */
	if (p0) jump .Ldcache_done
	jump .Ldcache_kill
	.p2align 5
.Ldcache_kill:
	dckill
	r2 = setbit(r2, #2)
.Ldcache_done:
	r3 = extractu(r2, #3, #16)	/* L2CFG */
	p0 = cmp.eq(r3, #0)
	if (!p0) jump .Ll2cache_done
	jump .Ll2cache_kill
	.p2align 5
.Ll2cache_kill:
	l2kill
.Ll2cache_done:
	syscfg = r2
	isync

	/* [0]: link address -> load address, 1M, RWX, global, cached. */
	r0 = lsr(r18, #11)
	r0 = or(r0, ##0xE7000010)
	r1 = ##0xC00FF000
	r2 = #0
	tlbw(r1:0, r2)

	/* [1]: the same page at its own address, to survive turning the
	   MMU on. */
	r1 = lsr(r18, #12)
	r1 = or(r1, ##0xC0000000)
	r2 = #1
	tlbw(r1:0, r2)
	isync

	r2 = syscfg
	r2 = setbit(r2, #0)
	syscfg = r2
	isync

	r2 = ##.Lvirtual
	jumpr r2

.Lvirtual:
	r1:0 = combine(#0, #0)
	r2 = #1
	tlbw(r1:0, r2)
	isync

	r0 = ##_start
	evb = r0

	r0 = ##__bss_start
	r1 = ##__bss_end
	r2 = #0
.Lbss_loop:
	p0 = cmp.gtu(r1, r0)
	if (!p0) jump .Lbss_done
	memw(r0++#4) = r2
	jump .Lbss_loop
.Lbss_done:

	call .Lthread_setup
	r1:0 = combine(r17, r16)
	r2 = r18
	call minivm_main
	jump minivm_context_restore_rte

.Lsecondary:
	call .Lthread_setup
	call minivm_secondary_main
	jump minivm_context_restore_rte

/*
 * Give this thread a boot stack and a context to trap into. Clobbers
 * r0-r3; returns to r31.
 */
.Lthread_setup:
	r0 = htid
	r1 = ##BOOT_STACK_SIZE
	r2 = add(r0, #1)
	r29 = ##minivm_boot_stacks
	r29 += mpyi(r2, r1)
	r1 = #320
	r3 = ##minivm_boot_ctx
	r3 += mpyi(r0, r1)
	sgp0 = r3
	r30 = #0
	jumpr r31
	.size _start, . - _start

/*
 * What a hardware thread runs when it has no virtual CPU to run: wait for
 * an interrupt. It runs in monitor mode with interrupts enabled, under a
 * context of its own, so the interrupt that ends the wait is taken through
 * the ordinary vector and saves nothing of value.
 *
 * QEMU also resumes a waiting thread when an interrupt is pending that the
 * thread cannot take, hence the loop.
 */
	.section .text, "ax", @progbits
	.globl minivm_idle_loop
	.type minivm_idle_loop, @function
	.p2align 2
minivm_idle_loop:
	r0 = #0
	wait(r0)
	jump minivm_idle_loop
	.size minivm_idle_loop, . - minivm_idle_loop

/* Take this hardware thread off line. Does not return. */
	.globl minivm_stop_thread
	.type minivm_stop_thread, @function
	.p2align 2
minivm_stop_thread:
	r2 = r0
	stop(r0)
	jump minivm_stop_thread
	.size minivm_stop_thread, . - minivm_stop_thread
