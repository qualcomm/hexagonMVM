/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

/*
 * Trap latency benchmark, built unchanged for two hosts so the numbers are
 * comparable:
 *
 *   -DH2      a guest of hexagon-hypervisor (linked with its libh2/booter)
 *   (default) a guest of minivm (tests/hvm/crt.S and lib.c)
 *
 * Each case executes the trap N times back to back between two reads of the
 * core's user-readable pcycle counter, so the loop overhead is nil and the
 * result is the average pcycles of one trap plus return. Run it under
 * hexagon-sim with --timing for cycle-accurate numbers. The guest may only
 * read the counter if the monitor lets it (SSR.CE): hexagon-hypervisor does,
 * and minivm does when built with its guest-counters feature.
 *
 * Cases (the trap1 numbers are those of the Hexagon Virtual Machine
 * interface):
 *   vmversion   trap1 #0, the cheapest virtual instruction
 *   vmgetie     trap1 #4
 *   vmsetie     trap1 #3, interrupts off then on, reported per call
 *   vmvpid      trap1 #20
 *   trap0evt    trap0 #40 delivered to the guest as an event, whose handler
 *               returns with vmrte: a full round trip through the guest
 *   vmsetvec, vmintop (a no-op), vmgetinfo, vmyield, vmgetregs: a spread of
 *               others, some that minivm can finish in assembly and some
 *               that need its Rust handlers
 */

#ifdef H2
#include <stdio.h>
#else
#include "../hvm/hvm.h"
#endif

typedef unsigned int u32_;
typedef unsigned long long u64_;

#define REP4(x) x x x x
#define REP16(x) REP4(REP4(x))
#define REP64(x) REP4(REP16(x))
#define REP256(x) REP4(REP64(x))
#define N 256
/* Bitmask of the cases to run, in the order of main(). */
#ifndef CASES
#define CASES 0xffff
#endif
static u32_ vecs;

static inline u64_ cycles(void)
{
	u64_ v;
	__asm__ volatile("%0 = c15:14" : "=r"(v));
	return v;
}

/* One case: run the body N times between pcycle reads; do it twice so the
   reported run starts with warm caches and TLB. */
#define CASE(name, body)                                                   \
	static u32_ name(void)                                             \
	{                                                                  \
		u64_ s, e;                                                 \
		s = cycles();                                              \
		REP256(body)                                               \
		e = cycles();                                              \
		s = cycles();                                              \
		REP256(body)                                               \
		e = cycles();                                              \
		return (u32_)(e - s);                                      \
	}

CASE(b_vmversion, __asm__ volatile("trap1(#0)" ::: "r0", "memory");)
CASE(b_vmgetie, __asm__ volatile("trap1(#4)" ::: "r0", "memory");)
CASE(b_vmsetie,
     __asm__ volatile("r0 = #0\n\ttrap1(#3)\n\tr0 = #1\n\ttrap1(#3)" ::: "r0", "memory");)
CASE(b_vmvpid, __asm__ volatile("trap1(#20)" ::: "r0", "memory");)
CASE(b_vmsetvec, __asm__ volatile("r0 = %0\n\ttrap1(#2)" ::"r"(vecs) : "r0", "memory");)
CASE(b_vmintop, __asm__ volatile("r0 = #0\n\tr1 = #0\n\tr2 = #0\n\ttrap1(#5)" ::: "r0", "r1", "r2", "memory");)
CASE(b_vmgetinfo, __asm__ volatile("r0 = #5\n\ttrap1(#26)" ::: "r0", "memory");)
CASE(b_vmyield, __asm__ volatile("trap1(#17)" ::: "r0", "memory");)
CASE(b_vmgetregs, __asm__ volatile("trap1(#22)" ::: "r0", "r1", "r2", "r3", "memory");)
CASE(b_trap0evt, __asm__ volatile("trap0(#40)" ::: "r0", "memory");)

/* Guest event vectors: only trap0 is expected. */
__asm__(".text\n"
	".p2align 6\n"
	".globl bench_vectors\n"
	"bench_vectors:\n"
	"	jump bench_bad\n"
	"	jump bench_bad\n"
	"	jump bench_bad\n"
	"	jump bench_bad\n"
	"	jump bench_bad\n"
	"	jump bench_trap0\n" /* 5: trap0 */
	"	jump bench_bad\n"
	"	jump bench_bad\n"
	"bench_trap0:\n"
	"	trap1(#1)\n" /* vmrte */
	"bench_bad:\n"
	"	jump bench_bad\n");
extern char bench_vectors[];

#ifdef H2
#define OUT(name, v) printf("BENCH %-10s %u.%02u pcycles\n", name, (v) / N, ((v) % N) * 100 / N)
#else
static void out(const char *name, u32_ v)
{
	char b[64], *p = b;
	const char *s = "BENCH ";
	while (*s)
		*p++ = *s++;
	while (*name)
		*p++ = *name++;
	*p++ = ' ';
	u32_ whole = v / N, frac = (v % N) * 100 / N;
	char t[12];
	int n = 0;
	do {
		t[n++] = '0' + whole % 10;
		whole /= 10;
	} while (whole);
	while (n)
		*p++ = t[--n];
	*p++ = '.';
	*p++ = '0' + frac / 10;
	*p++ = '0' + frac % 10;
	s = " pcycles\n";
	while (*s)
		*p++ = *s++;
	*p = 0;
	puts_(b);
}
#define OUT(name, v) out(name, v)
#endif

int main(void)
{
	/* Event vector for the trap0 case; interrupts off throughout. */
	register u32_ r0 __asm__("r0") = (u32_)bench_vectors;
	__asm__ volatile("trap1(#2)" : "+r"(r0)::"memory");
	r0 = 0;
	__asm__ volatile("trap1(#3)" : "+r"(r0)::"memory");

	if (CASES & 1)
		OUT("vmversion", b_vmversion());
	if (CASES & 2)
		OUT("vmgetie", b_vmgetie());
	if (CASES & 4)
		OUT("vmsetie", b_vmsetie() / 2);
	if (CASES & 8)
		OUT("vmvpid", b_vmvpid());
	if (CASES & 16)
		OUT("trap0evt", b_trap0evt());
	vecs = (u32_)bench_vectors;
	if (CASES & 32)
		OUT("vmsetvec", b_vmsetvec());
	if (CASES & 64)
		OUT("vmintop", b_vmintop());
	if (CASES & 128)
		OUT("vmgetinfo", b_vmgetinfo());
	if (CASES & 256)
		OUT("vmyield", b_vmyield());
	if (CASES & 512)
		OUT("vmgetregs", b_vmgetregs());

#ifdef H2
	printf("TEST PASSED\n");
#endif
	return 0;
}
