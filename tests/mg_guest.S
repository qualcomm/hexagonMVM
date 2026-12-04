/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * One of two guests that run side by side (tests/multi_guest.dts). The same
 * source is built twice; see the Makefile for what differs:
 *
 *   PASS_STR     "PASS A\n" or "PASS B\n", and FAIL_STR likewise
 *   MY_VMIDX     this guest's VM index (2 for the first guest, 3 for the
 *                second)
 *   MY_BASE      where this guest is loaded; it owns 1M from there
 *   OTHER_BASE   where the other guest is loaded
 *   OTHER_VMIDX  the other guest's VM index
 *   MY_INT       a virtual interrupt number (32 + L2VIC line) this guest owns
 *   OTHER_INT    one the other guest owns
 *   DELAY        iterations of a loop to run before reporting, so that a
 *                guest can be made to outlive the other
 *
 * The guest owns two hardware threads. It checks that it sees them as its
 * virtual CPUs 0 and 1 whichever they are, that it can run both and no
 * more, and that it cannot reach the other guest in any way: not its
 * memory, not its virtual CPUs, not its interrupt lines.
 */

#include "../hexagon_vm.h"

#define vmgetinfo trap1(#26)

#define FD_STDOUT	1
#define STACK_SIZE	1024
#define MY_SIZE		0x100000

#define INTOP_GLOBEN	1
#define INTOP_POST	9

#define CAUSE_RPROT	0x22
#define CAUSE_WPROT	0x23

#define VMID(vmidx, cpu)	(((vmidx) << 26) | ((cpu) << 10))

/* Fail unless reg == val; n says which check, in r6 for a debugger. These are assembler macros, not
   cpp's, because ## means something to cpp. */
	.macro CHECK n, reg, val
	{ p0 = cmp.eq(\reg, ##\val); r6 = #\n; if (!p0.new) jump:nt _fail }
	.endm

/* Run one access that the guest has no right to, or has, and check which
   exception it took (0 for none): PROBE n, the access, with its address in
   r3, then PROBE_END n, the cause expected. */
	.macro PROBE_BEGIN
	r5 = ##fault_cause
	r4 = #0
	memw(r5) = r4
	.endm

	.macro PROBE_END n, cause
	r5 = ##fault_cause
	r1 = memw(r5)
	CHECK \n, r1, \cause
	.endm

.section .start,"awx",@progbits
.global _start
_start:
	r29 = ##(stack0 + STACK_SIZE - 8)
	r0 = ##GUEST_event_vectors
	vmsetvec

	// 1, 2: this is virtual CPU 0 of the guest, whichever thread it is on.
	vmvpid
	r1 = lsr(r0, #26)
	CHECK 1, r1, MY_VMIDX
	r1 = extractu(r0, #16, #10)
	CHECK 2, r1, 0

	// 3: the guest has two hardware threads, not however many there are,
	// and sees them as the first two.
	r0 = #19
	vmgetinfo
	CHECK 3, r0, 3

	// 4, 5: start virtual CPU 1.
	r0 = ##second_cpu
	r1 = ##(stack1 + STACK_SIZE - 8)
	vmstart
	r1 = lsr(r0, #26)
	CHECK 4, r1, MY_VMIDX
	r1 = extractu(r0, #16, #10)
	CHECK 5, r1, 1

	// 6: and no more: the machine has other threads, which are not ours.
	r0 = ##second_cpu
	r1 = ##(stack2 + STACK_SIZE - 8)
	vmstart
	CHECK 6, r0, -1

	// 7, 8: the other guest's memory can be neither read nor written.
	r3 = ##OTHER_BASE
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 7, CAUSE_RPROT
	r3 = ##OTHER_BASE
	PROBE_BEGIN
	memw(r3) = r4
	PROBE_END 8, CAUSE_WPROT

	// 9: nor can the memory just past ours, which is in the same 4M page
	// as the first guest's identity map.
	r3 = ##(MY_BASE + MY_SIZE)
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 9, CAUSE_RPROT
	r3 = ##(MY_BASE - 4)
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 10, CAUSE_RPROT

	// 11: nor the monitor's.
	r3 = ##0x88f00000
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 11, CAUSE_RPROT

	// 12: our own memory is fine.
	r3 = ##(MY_BASE + MY_SIZE - 4)
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 12, 0
	r3 = ##(MY_BASE + 0x1000)
	PROBE_BEGIN
	r4 = memw(r3)
	PROBE_END 13, 0

	// 14: the other guest has no virtual CPU that we can post to...
	r0 = #INTOP_POST
	r1 = #5
	r2 = ##VMID(OTHER_VMIDX, 0)
	vmintop
	CHECK 14, r0, -1

	// 15: ...nor one that is ours but does not exist.
	r0 = #INTOP_POST
	r1 = #5
	r2 = ##VMID(MY_VMIDX, 2)
	vmintop
	CHECK 15, r0, -1

	// 16: our own virtual CPU 1 can be posted to.
	r0 = #INTOP_POST
	r1 = #5
	r2 = ##VMID(MY_VMIDX, 1)
	vmintop
	CHECK 16, r0, 0

	// 17: an interrupt line of the other guest's cannot be enabled...
	r0 = #INTOP_GLOBEN
	r1 = #OTHER_INT
	r2 = #0
	vmintop
	CHECK 17, r0, -1

	// 18: ...one of ours can.
	r0 = #INTOP_GLOBEN
	r1 = #MY_INT
	r2 = #0
	vmintop
	CHECK 18, r0, 0

	// 19: virtual CPU 1 saw itself as such. Let it go, and wait for its
	// word.
	r5 = ##release
	r4 = #1
	memw(r5) = r4
	r2 = ##5000000
	r5 = ##second_done
1:	r1 = memw(r5)
	{ p0 = cmp.eq(r1, #0); r2 = add(r2, #-1) }
	p1 = cmp.gt(r2, #0)
	if (!p0) jump 2f
	if (p1) jump 1b
2:	r1 = memw(r5)
	CHECK 19, r1, 1

	// A guest that stops does not take the others with it: the one with
	// the delay is still running well after the other has stopped.
	r2 = ##DELAY
1:	r2 = add(r2, #-1)
	p0 = cmp.gt(r2, #0)
	if (p0) jump 1b

	// Print the PASS message
	r0 = #5
	r1 = ##pass_args
	trap0(#0)

	r0 = #0			// vmstop takes why in r0: none, which is success
	vmstop

_fail:
	// Print the FAIL message and stop with a machine check, which makes
	// the machine's exit status a failure.
	r0 = #5
	r1 = ##fail_args
	trap0(#0)

	r5 = ##release		// let virtual CPU 1 go too, or the guest never ends
	r4 = #1
	memw(r5) = r4
	r0 = #4
	vmstop

/* Virtual CPU 1: confirm which one it is, say so, wait to be told to
   stop. */
second_cpu:
	vmvpid
	r1 = lsr(r0, #26)
	r2 = extractu(r0, #16, #10)
	p0 = cmp.eq(r1, #MY_VMIDX)
	p1 = cmp.eq(r2, #1)
	p0 = and(p0, p1)
	r4 = mux(p0, #1, #2)
	r5 = ##second_done
	memw(r5) = r4
	r5 = ##release
1:	r1 = memw(r5)
	p0 = cmp.eq(r1, #0)
	if (p0) jump 1b
	r0 = #0
	vmstop

/* The fault handler: note what went wrong, and go on after the access. */
GUEST_event_error:
	vmgetregs		// r1:0 = gssr:gelr, r3:2 = gbadva:gosp
	r4 = and(r1, #0xff)
	r5 = ##fault_cause
	memw(r5) = r4
	r0 = add(r0, #4)	// every access above is a packet of its own
	vmsetregs
	vmrte

GUEST_event_abort:
	r0 = #4
	vmstop

GUEST_event_trap0:
	vmrte

.p2align 8
GUEST_event_vectors:
	jump GUEST_event_abort           // 0: reserved
	jump GUEST_event_abort           // 1: machine check
	jump GUEST_event_error           // 2: general exception
	jump GUEST_event_abort           // 3: reserved
	jump GUEST_event_abort           // 4: reserved
	jump GUEST_event_trap0           // 5: trap0
	jump GUEST_event_abort           // 6: reserved
	jump GUEST_event_abort           // 7: interrupt

.data
.p2align 3
fault_cause:	.word 0
release:	.word 0
second_done:	.word 0

pass_str:	.string PASS_STR
pass_end:
fail_str:	.string FAIL_STR
fail_end:
pass_args:
	.word	FD_STDOUT
	.word	pass_str
	.word	pass_end - pass_str - 1
fail_args:
	.word	FD_STDOUT
	.word	fail_str
	.word	fail_end - fail_str - 1

.bss
.p2align 4
stack0:	.space STACK_SIZE
stack1:	.space STACK_SIZE
stack2:	.space STACK_SIZE
