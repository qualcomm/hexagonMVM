/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! Exception entry points: the Hexagon Virtual Machine `trap1` interface,
//! TLB fills, and forwarding of everything else to the guest.

use minivm_mem::translate::{varadix, TranslateCtx};
use minivm_types::asid::{AsidEntry, TranslationType};
use minivm_types::context::ThreadContext;
use minivm_types::regs::Ssr;
use minivm_types::translate::Translation;
use minivm_types::vm::{GSSR_IE, GSSR_UM, VM_VERSION};

use crate::arch;
use crate::hwint;
use crate::mon::{self, Mon, State, VcpuInit, FIRST_GUEST_TLB, MAX_HT};
use minivm_mem::guestmap::AccessMap;

// Hardware exception causes that are reported to the guest under a
// different code, or raised by the monitor itself.
const CAUSE_XPROT: u32 = 0x11;
const CAUSE_XUSER: u32 = 0x12;
const CAUSE_PRIVILEGE: u32 = 0x1b;
const CAUSE_RPROT: u32 = 0x22;
const CAUSE_WPROT: u32 = 0x23;
const CAUSE_TLBMISS_RW_WRITE: u32 = 0x71;

/// Run a handler for an event taken from a virtual CPU.
///
/// An event taken from anything else — the idle loop, or early boot — has
/// no guest to report to and no business happening.
fn guest_event(ctx: *mut ThreadContext, what: &[u8], f: impl FnOnce(&mut Mon, usize)) {
    let cpu = arch::htid();
    if !mon::is_vcpu_ctx(cpu, ctx) {
        let (ssr, elr) = unsafe { ((*ctx).ssr, (*ctx).elr) };
        crate::fatal(what, ssr, elr);
    }
    let mut m = mon::lock_for(cpu);
    f(&mut m, cpu);
    m.leave(cpu);
}

#[no_mangle]
pub extern "C" fn minivm_trap1(ctx: *mut ThreadContext) {
    guest_event(ctx, b"trap1 in the monitor", |m, cpu| {
        let trap = m.cpus[cpu].ctx.ssr & 0xff;
        if !m.cpus[cpu].guest_kernel() {
            // The virtual machine interface belongs to the guest kernel.
            m.cpus[cpu].error_event(0, CAUSE_PRIVILEGE);
            return;
        }
        trap1(m, cpu, trap);
    });
}

/// The virtual instructions.
///
/// vmrte and vmsetie, and a guest's trap0 events, are also handled in
/// entry.S, before the context is saved and without coming here: they are
/// what a guest does most. They do exactly what the arms below do, and hand
/// over to this code whenever the case is not plain (interrupt work pending,
/// no event vector); change one, change the other.
fn trap1(m: &mut Mon, cpu: usize, trap: u32) {
    let (r0, r1, r2, r3) = {
        let c = &m.cpus[cpu];
        (c.r(0), c.r(1), c.r(2), c.r(3))
    };
    match trap {
        // vmversion
        0 => m.cpus[cpu].set_r0(VM_VERSION),
        // vmrte: return from an event
        1 => {
            let c = &mut m.cpus[cpu];
            let gssr = c.ctx.gssr;
            if gssr & GSSR_UM != 0 {
                let sp = (c.ctx.r2928 >> 32) as u32;
                c.ctx.r2928 = ((c.ctx.gosp as u64) << 32) | (c.ctx.r2928 & 0xFFFF_FFFF);
                c.ctx.gosp = sp;
                c.ctx.ssr &= !(1 << Ssr::GUEST_BIT);
            }
            c.ctx.elr = c.ctx.gelr;
            if gssr & GSSR_IE != 0 {
                // May turn straight into the next interrupt event.
                m.enable_ie(cpu);
            }
        }
        // vmsetvec
        2 => {
            m.cpus[cpu].ctx.gevb = r0;
            m.cpus[cpu].set_r0(0);
        }
        // vmsetie
        3 => {
            let prev = if r0 & 1 != 0 {
                m.enable_ie(cpu)
            } else {
                m.disable_ie(cpu)
            };
            // If enabling took an interrupt, the guest sees this return
            // value when its handler returns here.
            m.cpus[cpu].set_r0(prev as u32);
        }
        // vmgetie
        4 => {
            let ie = m.cpus[cpu].ie();
            m.cpus[cpu].set_r0(ie as u32);
        }
        // vmintop
        5 => {
            let ret = m.intop(cpu, r0, r1, r2);
            m.cpus[cpu].set_r0(ret as u32);
        }
        // vmclrmap
        10 => {
            clrmap(m, cpu, r0, r1);
            m.cpus[cpu].set_r0(0);
        }
        // vmnewmap
        11 => {
            let ret = newmap(m, cpu, r0, r1, r2 != 0, r3);
            m.cpus[cpu].set_r0(ret);
        }
        // vmcache
        13 => m.cpus[cpu].set_r0(crate::cache::vmcache(r0) as u32),
        // vmgettime
        14 => {
            let g = m.guest_of(cpu);
            m.cpus[cpu].ctx.r0100 = m.now().wrapping_add(m.guests[g].cycle_offset);
            m.cpus[cpu].ctx.r0302 = m.guests[g].pktcount;
        }
        // vmsettime
        15 => {
            let g = m.guest_of(cpu);
            m.guests[g].cycle_offset = m.cpus[cpu].ctx.r0100.wrapping_sub(m.now());
            m.guests[g].pktcount = m.cpus[cpu].ctx.r0302;
        }
        // vmwait
        16 => match m.do_work(cpu) {
            // Either it was just taken as an event or the guest's
            // interrupts are off; vmwait returns its number in both cases.
            Some(intno) => m.cpus[cpu].set_r0(intno),
            None => m.cpus[cpu].state = State::Waiting,
        },
        // vmyield: every virtual CPU has a hardware thread to itself
        17 => m.cpus[cpu].set_r0(0),
        // vmstart
        18 => {
            let ret = start(m, cpu, r0, r1);
            m.cpus[cpu].set_r0(ret);
        }
        // vmstop
        19 => stop(m, cpu, r0),
        // vmvpid
        20 => {
            let id = m.vpid(cpu).0;
            m.cpus[cpu].set_r0(id);
        }
        // vmsetregs
        21 => {
            let c = &mut m.cpus[cpu].ctx;
            (c.gelr, c.gssr, c.gosp, c.gbadva) = (r0, r1, r2, r3);
        }
        // vmgetregs
        22 => {
            let c = &mut m.cpus[cpu].ctx;
            c.r0100 = ((c.gssr as u64) << 32) | c.gelr as u64;
            c.r0302 = ((c.gbadva as u64) << 32) | c.gosp as u64;
        }
        // vmtimerop
        24 => {
            let arg = m.cpus[cpu].ctx.r0302;
            m.cpus[cpu].ctx.r0100 = m.timerop(cpu, r0, arg);
        }
        // vmpmuconfig
        25 => m.cpus[cpu].set_r0(0),
        // vmgetinfo
        26 => {
            let v = info(m, cpu, r0);
            m.cpus[cpu].set_r0(v);
        }
        // Not a virtual instruction: an error event, as for one from user
        // mode.
        _ => m.cpus[cpu].error_event(0, CAUSE_PRIVILEGE),
    }
}

/// `vmstart`: a new virtual CPU at `pc`, sharing the caller's address space
/// and event vector. Returns its id, or -1.
#[inline(never)]
fn start(m: &mut Mon, me: usize, pc: u32, sp: u32) -> u32 {
    if pc & 3 != 0 || sp & 7 != 0 {
        return !0;
    }
    let Some(cpu) = m.free_cpu(m.guest_of(me)) else {
        return !0;
    };
    let (ssr, usr, ccr, gevb) = {
        let c = &m.cpus[me].ctx;
        (c.ssr, (c.usrp30 >> 32) as u32, c.ccr, c.gevb)
    };
    // The new CPU holds its own reference to the address space.
    let asid = Ssr::new(ssr).asid() as u32;
    let e = *m.asids.get(asid);
    let Some(ty) = TranslationType::from_raw(e.trans_type()) else {
        return !0;
    };
    m.asids.inc(e.ptb, ty, false, e.extra(), e.vmid(), |_| {});
    // Its extension enables start clear, so that first use faults to the
    // guest.
    m.create_vcpu(
        cpu,
        VcpuInit {
            pc,
            sp,
            arg: 0,
            asid,
            usr,
            ccr,
            gevb,
        },
    );
    m.wake(cpu);
    m.vpid(cpu).0
}

/// `vmstop`: the calling virtual CPU is done. When the last one of its
/// guest goes, so does the guest: its hardware threads idle for good, and
/// its interrupt lines go quiet. The other guests carry on, and when the
/// last guest is gone so is the machine, with the strongest status any
/// virtual CPU stopped with.
#[inline(never)]
fn stop(m: &mut Mon, cpu: usize, status: u32) {
    let asid = Ssr::new(m.cpus[cpu].ctx.ssr).asid() as u32;
    m.asids.dec(asid);
    m.cpus[cpu].state = State::Off;
    m.cancel_timeout(cpu);
    m.stop_reason = m.stop_reason.merge(status);
    let g = m.guest_of(cpu);
    m.guests[g].num_cpus -= 1;
    if m.guests[g].num_cpus != 0 {
        return;
    }
    m.guests[g].done = true;
    m.quiesce_lines(g);
    if m.guests.iter().all(|g| !g.active || g.done) {
        m.begin_shutdown(cpu, m.stop_reason.exit_code());
    }
}

/// `vmnewmap`: switch the calling virtual CPU to another address space.
/// For a varadix map, `extra` is the width of the virtual page number.
#[inline(never)]
fn newmap(m: &mut Mon, cpu: usize, ptb: u32, ty: u32, invalidate: bool, extra: u32) -> u32 {
    let Some(ty) = u8::try_from(ty).ok().and_then(TranslationType::from_raw) else {
        return !0;
    };
    // Only varadix has a fourth argument; Linux leaves whatever was in r3,
    // which must not make otherwise identical maps different spaces. A
    // varadix map that cannot translate anything fails here, before the
    // guest loses the space it is running in.
    let extra = match ty {
        TranslationType::Varadix if varadix::valid_root(ptb, extra) => extra as u8,
        TranslationType::Varadix => return !0,
        _ => 0,
    };
    let old = Ssr::new(m.cpus[cpu].ctx.ssr).asid() as u32;
    let vmid = m.asids.get(old).vmid();
    // A recycled ASID, or one the guest says has changed, must not keep
    // translations from before.
    let Some(new) = m
        .asids
        .inc(ptb, ty, invalidate, extra, vmid, |asid| unsafe {
            arch::tlbinvasid(asid)
        })
    else {
        return !0;
    };
    m.asids.dec(old);
    let c = &mut m.cpus[cpu].ctx;
    c.ssr = Ssr::new(c.ssr).with_asid(new as u8).0;
    0
}

/// `vmclrmap`: the guest changed the translations of the `bytes` bytes
/// at `va`.
#[inline(never)]
fn clrmap(m: &mut Mon, cpu: usize, va: u32, bytes: u32) {
    let pages = minivm_mem::tlb_fill::pages_spanned(va, bytes);
    if pages == 0 {
        return;
    }
    let asid = Ssr::new(m.cpus[cpu].ctx.ssr).asid() as u32;
    unsafe {
        if pages > 1 {
            arch::tlbinvasid(asid);
        } else {
            let idx = arch::tlbp((asid << 20) | (va >> 12));
            // A hit below FIRST_GUEST_TLB is one of the monitor's own.
            if idx & 0x8000_0000 == 0 && idx >= FIRST_GUEST_TLB {
                arch::tlbw(0, idx);
            }
        }
    }
}

/// `vmgetinfo`. The codes are those of `minivm_types::info::InfoType`.
#[inline(never)]
fn info(m: &Mon, cpu: usize, code: u32) -> u32 {
    let p = &m.plat;
    match code {
        0 => 0, // build id
        1 => {
            minivm_types::info::BootFlags(0)
                .with_have_hvx(p.coproc_present != 0)
                .0
        }
        2 => 0, // STLB: none
        3 => arch::syscfg(),
        4 => 0, // livelock
        5 => p.rev,
        6 => p.ss_base,
        7 => m.tlb_size - FIRST_GUEST_TLB,
        8 => m.tlb_size,
        9 => m.phys_base,
        10 => p.l2tcm_base,
        11 | 12 => 0,    // L2 array size, TCM size
        13 => 0x10_0000, // the monitor is one 1M page
        14 => 1,
        15 => p.l2vic_base,
        16 => p.qtimer_base,
        17 => hwint::TIMER_INT,
        18 => 0, // no kernel error
        // A mask of the guest's hardware threads, which it numbers from 0:
        // however many it has, it sees them as the lowest bits.
        19 => 1u32
            .checked_shl(m.guests[m.guest_of(cpu)].num_threads())
            .map_or(!0, |b| b - 1),
        20 => p.l2tag_size,
        21 | 22 => 0,
        23 => p.cfg_base >> 16,
        24 => {
            if p.coproc_present != 0 {
                1 << p.hvx_vec_log_length
            } else {
                0
            }
        }
        25 | 34 => p.ext_contexts,
        26 => 0, // the guest switches HVX context itself
        27 => p.vtcm_base,
        28 => p.vtcm_size_kb,
        29 => 0,
        30 => p.l2line_size,
        33 => p.l1d_size_kb,
        31 | 32 | 35..=45 => 0,
        _ => !0,
    }
}

/// `trap0(#31)`, the hardware configuration call the Linux port makes.
#[inline(never)]
fn hwconfig(m: &mut Mon, cpu: usize) -> u32 {
    const EXTBITS: u32 = 3;
    const VLENGTH: u32 = 4;
    const SYSCFG_V2X: u32 = 1 << 7;

    let c = &mut m.cpus[cpu];
    let (op, a, b) = (c.r(0), c.r(2), c.r(3));
    match op {
        // Coprocessor enable (XE) and which extension context (XA) this
        // virtual CPU uses.
        EXTBITS => {
            let ssr = c.ctx.ssr & !(Ssr::XA_MASK | (1 << Ssr::XE_BIT));
            c.ctx.ssr = ssr | ((a << Ssr::XA_SHIFT) & Ssr::XA_MASK) | ((b & 1) << Ssr::XE_BIT);
            0
        }
        // Vector length, as log2 bytes: anything above the native length
        // selects double-length vectors.
        VLENGTH => {
            let cur = arch::syscfg();
            let new = if a > m.plat.hvx_vec_log_length {
                cur | SYSCFG_V2X
            } else {
                cur & !SYSCFG_V2X
            };
            if new != cur {
                unsafe { arch::set_syscfg(new) };
            }
            0
        }
        _ => !0,
    }
}

/// `trap0`. A guest's `trap0` is forwarded to it as an event, which entry.S
/// does by itself unless the guest has no event vector, the call is the
/// hardware configuration one (trap 31), or it did not come from a virtual
/// CPU at all; those come here.
#[no_mangle]
pub extern "C" fn minivm_trap0(ctx: *mut ThreadContext) {
    let cpu = arch::htid();
    if !mon::is_vcpu_ctx(cpu, ctx) {
        // Semihosting from the monitor's own boot code: the simulator has
        // already done the work.
        return;
    }
    let mut m = mon::lock_for(cpu);
    let trapno = m.cpus[cpu].ctx.ssr & 0xff;
    if trapno == 31 && m.cpus[cpu].guest_kernel() {
        let ret = hwconfig(&mut m, cpu);
        m.cpus[cpu].set_r0(ret);
    } else if trapno == 0 && m.cpus[cpu].ctx.gevb == 0 {
        // Semihosting from a guest too simple to have an event vector.
    } else {
        m.cpus[cpu].trap0_event(trapno);
    }
    m.leave(cpu);
}

#[no_mangle]
pub extern "C" fn minivm_error(ctx: *mut ThreadContext) {
    let badva = arch::badva();
    guest_event(ctx, b"exception in the monitor", |m, cpu| {
        let cause = m.cpus[cpu].ctx.ssr & 0xff;
        // The guest takes the faulting address from GBADVA, but an
        // execute-permission fault does not set BADVA (hexagon-sim leaves
        // it alone): the address is the packet's, in ELR.
        let addr = match cause {
            CAUSE_XPROT | CAUSE_XUSER => m.cpus[cpu].ctx.elr,
            _ => badva,
        };
        m.cpus[cpu].error_event(addr, cause);
    });
}

/// What the translators may see of the guest whose address space is being
/// walked: the memory it owns, and nothing else.
struct GuestView<'a> {
    access: &'a AccessMap,
}

impl TranslateCtx for GuestView<'_> {
    fn translate(&self, input: Translation, info: AsidEntry) -> Translation {
        minivm_mem::translate::translate(self, input, info)
    }
    fn vmblock_guestmap(&self, _vmidx: u8) -> AsidEntry {
        AsidEntry::EMPTY
    }
    // The translators' own fence is a single range, and a guest's memory is
    // several, so it is left wide open; `confine` holds every translation
    // to the guest's real ranges and cuts a large page down to the one that
    // holds the faulting address, where a fence would refuse it.
    fn vmblock_fence_lo(&self, _vmidx: u8) -> u32 {
        0
    }
    fn vmblock_fence_hi(&self, _vmidx: u8) -> u32 {
        u32::MAX
    }
    fn tcm_range(&self) -> (u32, u32) {
        (0, 0)
    }
    fn vtcm_range(&self) -> (u32, u32) {
        (0, 0)
    }
    fn physread_dword(&self, pa: u64) -> u64 {
        // A paging structure outside the guest's own memory reads as an
        // invalid entry, so a guest cannot make the monitor read other
        // physical memory, or its devices' registers.
        if !pa
            .checked_add(8)
            .is_some_and(|end| self.access.holds_memory(pa, end))
        {
            return 0;
        }
        // A page-table walk must not itself miss in the TLB.
        arch::phys_read32(pa) as u64 | ((arch::phys_read32(pa + 4) as u64) << 32)
    }
}

#[no_mangle]
pub extern "C" fn minivm_tlbmiss(ctx: *mut ThreadContext) {
    let badva = arch::badva();
    guest_event(ctx, b"TLB miss in the monitor", |m, cpu| {
        let ssr = m.cpus[cpu].ctx.ssr;
        // An instruction fetch miss reports its address through ELR, not
        // BADVA (hexagon-sim leaves BADVA alone; QEMU happens to set it):
        // the packet at ELR, or for cause 0x61 the next page, which a
        // packet starting at ELR runs into. Only icinva (0x62) and data
        // accesses use BADVA.
        let va = match ssr & 0xff {
            0x60 => m.cpus[cpu].ctx.elr,
            0x61 => m.cpus[cpu].ctx.elr.wrapping_add(16),
            _ => badva,
        };
        let asid = Ssr::new(ssr).asid() as u32;
        let info = *m.asids.get(asid);
        let g = m.guest_of(cpu);
        let access = m.guests[g].access;
        let view = GuestView { access: &access };
        let entry = if info.is_empty() {
            0
        } else {
            let mut trans =
                minivm_mem::translate::translate(&view, Translation::default_for_va(va), info);
            let arch = m.plat.arch.expect("architecture validated at boot");
            let max_size = arch.max_page_size() as u8;
            if trans.size() > max_size {
                trans = trans.with_size(max_size);
            }
            let monitor = (m.phys_base as u64, m.phys_end as u64);
            // Only the registers the monitor uses: the 4M page it maps them
            // with covers other devices of the subsystem block, which are the
            // guest's (the QCS6490's clock controller, for instance, is at
            // 0x0a340000, below its L2VIC at 0x0a390000).
            let l2vic = (
                m.plat.l2vic_base as u64,
                m.plat.l2vic_base as u64 + hwint::L2VIC_SIZE as u64,
            );
            let qtimer = (
                m.plat.qtimer_base as u64,
                m.plat.qtimer_base as u64 + hwint::QTIMER_SIZE as u64,
            );
            // Reservations keep a cooperative OS allocator away from these
            // pages; this check is the actual guest access-control boundary.
            // It holds every translation type to the guest's own memory and
            // devices, and keeps the monitor's out of its reach whatever
            // they were configured to be. A large page that reaches
            // anything else is cut down to what is clear.
            trans =
                minivm_mem::tlb_fill::confine(trans, max_size, &access, &[monitor, l2vic, qtimer]);
            // An entry is installed with whatever permissions the guest's
            // mapping has; an access those do not allow then takes a
            // protection exception, which goes to the guest as is.
            minivm_mem::tlb_fill::tlbfmt_from_translation(
                trans,
                va,
                asid,
                max_size,
                arch >= minivm_types::arch::ArchVersion::V73,
            )
        };
        if entry == 0 {
            // No mapping at all: a page fault, named after the access.
            let cause = match ssr & 0xff {
                0x60..=0x62 => CAUSE_XPROT,
                CAUSE_TLBMISS_RW_WRITE => CAUSE_WPROT,
                _ => CAUSE_RPROT,
            };
            m.cpus[cpu].error_event(va, cause);
            return;
        }
        // The TLB is shared by every hardware thread, so another virtual
        // CPU may have filled this page already; a second entry for it
        // would be a multiple match.
        if arch::tlbp((asid << 20) | (va >> 12)) & 0x8000_0000 != 0 {
            let idx = m.tlb_next;
            m.tlb_next = if idx + 1 >= m.tlb_size {
                FIRST_GUEST_TLB
            } else {
                idx + 1
            };
            unsafe { arch::tlbw(entry, idx) };
        }
    });
}

#[no_mangle]
pub extern "C" fn minivm_interrupt(ctx: *mut ThreadContext) {
    let cpu = arch::htid();
    let core_int = unsafe { (*ctx).ssr } & 0x1f;
    let mut m = mon::lock_for(cpu);
    hwint::interrupt(&mut m, cpu, core_int);
    m.leave(cpu);
}

#[no_mangle]
pub extern "C" fn minivm_unexpected(ctx: *mut ThreadContext) {
    let (ssr, elr) = unsafe { ((*ctx).ssr, (*ctx).elr) };
    crate::fatal(b"unexpected event", ssr, elr);
}

const _: () = assert!(MAX_HT <= 16);
