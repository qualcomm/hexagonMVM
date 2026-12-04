/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! minivm: a small Hexagon Virtual Machine monitor.
//!
//! It runs one guest that speaks the Hexagon Virtual Machine interface (the
//! `trap1` calls of the HVM specification and the extensions the Linux
//! port uses), with one virtual CPU per hardware thread. That is what a
//! Hexagon Linux kernel needs.
//!
//! The machine starts minivm as firmware, with a device tree pointer in
//! r1:r0, and has already loaded the guest. [`entry.S`](../entry.S) gets
//! each hardware thread to `minivm_main` or `minivm_secondary_main`; both
//! return into `minivm_context_restore_rte`, which resumes whatever context
//! SGP0 points at. From then on the monitor only runs in the exception
//! handlers in `traps`.

#![no_std]
#![no_main]

mod arch;
mod cache;
mod console;
mod discovery;
mod hwint;
mod mon;
mod panic;
mod semihosting;
mod traps;

use minivm_types::asid::TranslationType;
use minivm_types::config::OffsetConfig;
use minivm_types::regs::boot_defaults::{THREAD_CCR, THREAD_USR};

use core::sync::atomic::{AtomicU32, Ordering};

use minivm_mem::guestmap::{AccessMap, AddError};
use mon::{tlb, va, Guest, VcpuInit, LINE_WORDS, MAX_GUESTS, MAX_HT};

const MINIVM_LINK_ADDR: u32 = 0xff00_0000;

/// Where a guest is expected when there is no device tree to say.
const DEFAULT_GUEST_ADDR: u32 = 0xa000_0000;

const SIZE_4K: u32 = 0;
const SIZE_4M: u32 = 5;
const PERM_R: u32 = 0x2;
const PERM_RW: u32 = 0x6;
const CACHE_DEVICE: u32 = 0x4;
const CACHE_MEMORY: u32 = 0x7;

const SYSCFG_GIE: u32 = 1 << 4;
const SYSCFG_PCYCLEEN: u32 = 1 << 6;
const SYSCFG_PM: u32 = 1 << 9;
const SYSCFG_BQ: u32 = 1 << 13;
const SYSCFG_DMT: u32 = 1 << 15;

/// The monitor cannot continue. Say why and take the machine down.
pub fn fatal(what: &[u8], ssr: u32, elr: u32) -> ! {
    console::puts(b"minivm: FATAL: ");
    console::puts(what);
    console::puts(b"\n");
    console::field(b"  hthread ", arch::htid() as u32);
    console::field(b"  ssr     ", ssr);
    console::field(b"  elr     ", elr);
    console::field(b"  badva   ", arch::badva());
    die();
}

/// Stop every hardware thread, with a failing exit status.
pub fn die() -> ! {
    mon::abandon(1);
}

/// What the device tree says that the monitor cares about.
struct BootInfo {
    /// Physical address of the device tree, to hand to the guest.
    dtb: u32,
    /// Physical address of a PL011 to print on.
    uart: Option<u32>,
    /// Where the guest image is loaded and entered: `/chosen/hvm,guest-entry`
    /// if present, otherwise the start of the first `/memory` node.
    guest_entry: Option<u32>,
    /// A `/memory` range the guest would think it owns that holds part of
    /// the monitor, with nothing in `/reserved-memory` or the memory
    /// reservation block to keep it off.
    monitor_exposed: Option<(u64, u64)>,
    caches: cache::DtCaches,
    /// L2VIC lines to make level triggered: `/chosen/hvm,l2vic-level-lines`.
    level_lines: hwint::LineSet,
    /// The guests `/hvm` describes, if it does.
    guests: [Option<GuestCfg>; MAX_GUESTS],
    /// What is wrong with `/hvm`, if something is.
    guests_error: Option<&'static [u8]>,
}

/// One guest, as `/hvm` describes it.
///
/// ```text
/// hvm {
///     guest@0 {
///         hvm,cpus = <0 1>;               // its hardware threads
///         hvm,entry = <0xa0000000>;       // where it is loaded and entered
///         hvm,dtb = <0x8a000000>;         // its own device tree, for r0
///         hvm,memory = <0xa0000000 0x4000000>;   // <base size> pairs
///         hvm,mmio = <0x10000000 0x1000>;        // <base size> pairs
///         hvm,interrupts = <47>;          // L2VIC lines
///     };
/// };
/// ```
///
/// Every number is one cell, so a physical address below 4G. A guest can map
/// and interrupt what its node lists, and nothing else; nothing may be in
/// two guests' nodes.
#[derive(Clone, Copy)]
struct GuestCfg {
    threads: u32,
    entry: u32,
    dtb: u32,
    access: AccessMap,
    lines: [u32; LINE_WORDS],
}

/// A property holding one address or size, of one or two cells.
fn prop_u64(node: &fdt::node::FdtNode, name: &str) -> Option<u64> {
    let v = node.property(name)?.value;
    match v.len() {
        4 => Some(u32::from_be_bytes(v.try_into().ok()?) as u64),
        8 => Some(u64::from_be_bytes(v.try_into().ok()?)),
        _ => None,
    }
}

fn prop_u32(node: &fdt::node::FdtNode, name: &str) -> Option<u32> {
    prop_u64(node, name).and_then(|v| u32::try_from(v).ok())
}

/// The cells of a node's property, or none if it has none.
fn cells<'a>(node: &fdt::node::FdtNode<'_, 'a>, name: &str) -> impl Iterator<Item = u32> + 'a {
    let value: &'a [u8] = node.property(name).map_or(&[], |p| p.value);
    value
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_be_bytes(*c))
}

/// Read a guest's `<base size>` pairs into `add`.
fn add_ranges(
    node: &fdt::node::FdtNode,
    name: &str,
    mut add: impl FnMut(u64, u64) -> Result<(), AddError>,
) -> Result<(), &'static [u8]> {
    let mut cells = cells(node, name);
    while let Some(base) = cells.next() {
        let Some(size) = cells.next() else {
            return Err(b"an hvm range has a base and no size");
        };
        let end = base as u64 + size as u64;
        match add(base as u64, end) {
            Ok(()) => {}
            Err(AddError::Empty) => return Err(b"an hvm range is empty"),
            Err(AddError::Full) => return Err(b"a guest has too many hvm ranges"),
        }
    }
    Ok(())
}

fn parse_guest(node: &fdt::node::FdtNode) -> Result<GuestCfg, &'static [u8]> {
    let mut cfg = GuestCfg {
        threads: 0,
        entry: 0,
        dtb: 0,
        access: AccessMap::new(),
        lines: [0; LINE_WORDS],
    };
    for t in cells(node, "hvm,cpus") {
        if t >= MAX_HT as u32 {
            return Err(b"hvm,cpus names a hardware thread the monitor has no room for");
        }
        cfg.threads |= 1 << t;
    }
    if cfg.threads == 0 {
        return Err(b"a guest has no hvm,cpus");
    }
    cfg.entry = prop_u32(node, "hvm,entry").ok_or(&b"a guest has no hvm,entry"[..])?;
    cfg.dtb = prop_u32(node, "hvm,dtb").unwrap_or(0);
    add_ranges(node, "hvm,memory", |s, e| cfg.access.add_memory(s, e))?;
    add_ranges(node, "hvm,mmio", |s, e| cfg.access.add_mmio(s, e))?;
    if cfg.access.memory().is_empty() {
        return Err(b"a guest has no hvm,memory");
    }
    for line in cells(node, "hvm,interrupts") {
        if line >= hwint::L2VIC_LINES {
            return Err(b"hvm,interrupts names a line the L2VIC does not have");
        }
        cfg.lines[(line / 32) as usize] |= 1 << (line % 32);
    }
    Ok(cfg)
}

/// Read the guests of `/hvm`, if there is one.
fn read_guests(fdt: &fdt::Fdt, info: &mut BootInfo) {
    let Some(hvm) = fdt.find_node("/hvm") else {
        return;
    };
    let mut n = 0;
    for node in hvm.children() {
        if n == MAX_GUESTS {
            info.guests_error = Some(b"/hvm has more guests than the monitor runs");
            return;
        }
        match parse_guest(&node) {
            Ok(cfg) => info.guests[n] = Some(cfg),
            Err(e) => {
                info.guests_error = Some(e);
                return;
            }
        }
        n += 1;
    }
    if n == 0 {
        info.guests_error = Some(b"/hvm has no guests");
    }
}

/// The ranges of a node's `reg`, as (start, end).
fn reg_ranges<'b>(node: fdt::node::FdtNode<'b, '_>) -> impl Iterator<Item = (u64, u64)> + 'b {
    node.reg().into_iter().flatten().filter_map(|r| {
        let start = r.starting_address as usize as u64;
        start
            .checked_add(r.size.unwrap_or(0) as u64)
            .map(|end| (start, end))
    })
}

/// A `/memory` range overlapping `[lo, hi)`, unless something reserves
/// all of `[lo, hi)`.
fn find_exposed(fdt: &fdt::Fdt, lo: u64, hi: u64) -> Option<(u64, u64)> {
    let covers = |(s, e): (u64, u64)| s <= lo && hi <= e;
    let reserved_node = fdt
        .find_node("/reserved-memory")
        .into_iter()
        .flat_map(|n| n.children())
        .flat_map(reg_ranges)
        .any(covers);
    let reserved_block = fdt.memory_reservations().any(|r| {
        let s = r.address() as usize as u64;
        s.checked_add(r.size() as u64)
            .is_some_and(|e| covers((s, e)))
    });
    if reserved_node || reserved_block {
        return None;
    }
    fdt.all_nodes()
        .filter(|n| n.name == "memory" || n.name.starts_with("memory@"))
        .flat_map(reg_ranges)
        .find(|&(s, e)| s < hi && lo < e)
}

/// Look at the device tree the machine passed, if it passed one.
/// `monitor` is the physical range the monitor occupies.
///
/// The blob is mapped only for the duration of the call.
fn read_fdt(fdt_phys: u64, monitor: (u64, u64)) -> BootInfo {
    const WINDOW: u32 = 0x40_0000;
    let mut info = BootInfo {
        dtb: 0,
        uart: None,
        guest_entry: None,
        monitor_exposed: None,
        caches: cache::DtCaches::default(),
        level_lines: hwint::LineSet::default(),
        guests: [None; MAX_GUESTS],
        guests_error: None,
    };

    if fdt_phys == 0 || fdt_phys > u32::MAX as u64 || fdt_phys & 3 != 0 {
        return info;
    }
    // 0xd00dfeed, stored big-endian.
    if arch::phys_read32(fdt_phys) != 0xedfe_0dd0 {
        return info;
    }
    let pa = fdt_phys as u32;
    let size = u32::from_be(arch::phys_read32(fdt_phys + 4));
    let base = pa & !(WINDOW - 1);
    let offset = pa - base;
    let Some(end) = offset.checked_add(size) else {
        return info;
    };
    let Some(second_base) = base.checked_add(WINDOW) else {
        return info;
    };
    if size < 40 || end > 2 * WINDOW {
        return info;
    }
    info.dtb = pa;

    unsafe {
        arch::tlbw(
            arch::tlb_entry(va::FDT, base, SIZE_4M, PERM_R, CACHE_MEMORY),
            tlb::FDT0,
        );
        arch::tlbw(
            arch::tlb_entry(va::FDT + WINDOW, second_base, SIZE_4M, PERM_R, CACHE_MEMORY),
            tlb::FDT1,
        );
    }
    let blob =
        unsafe { core::slice::from_raw_parts((va::FDT + offset) as *const u8, size as usize) };
    if let Ok(fdt) = fdt::Fdt::new(blob) {
        let first_reg = |node: fdt::node::FdtNode| {
            node.reg()
                .and_then(|mut r| r.next())
                .and_then(|r| u32::try_from(r.starting_address as u64).ok())
        };
        info.uart = fdt.find_compatible(&["arm,pl011"]).and_then(first_reg);
        info.guest_entry = fdt
            .find_node("/chosen")
            .and_then(|c| prop_u32(&c, "hvm,guest-entry"))
            .or_else(|| fdt.find_node("/memory").and_then(first_reg));
        if let Some(lines) = fdt
            .find_node("/chosen")
            .and_then(|c| c.property("hvm,l2vic-level-lines"))
        {
            for cell in lines.value.chunks_exact(4) {
                let line = u32::from_be_bytes([cell[0], cell[1], cell[2], cell[3]]);
                hwint::add_line(&mut info.level_lines, line);
            }
        }
        info.monitor_exposed = find_exposed(&fdt, monitor.0, monitor.1);
        read_guests(&fdt, &mut info);
        if let Some(cpu) = fdt.find_node("/cpus/cpu@0") {
            info.caches.d_size = prop_u32(&cpu, "d-cache-size");
            info.caches.d_line = prop_u32(&cpu, "d-cache-line-size");
            info.caches.d_sets = prop_u32(&cpu, "d-cache-sets");
            info.caches.l2_size = prop_u32(&cpu, "next-level-cache")
                .and_then(|ph| fdt.find_phandle(ph))
                .and_then(|l2| prop_u32(&l2, "cache-size"));
        }
    }
    unsafe {
        arch::tlbw(0, tlb::FDT0);
        arch::tlbw(0, tlb::FDT1);
    }
    info
}

/// Boot thread entry, called from entry.S with the MMU on.
///
/// `fdt_phys` is what the machine passed in r1:r0 and `phys_base` is where
/// the monitor image was loaded.
#[no_mangle]
pub extern "C" fn minivm_main(fdt_phys: u64, phys_base: u32) {
    extern "C" {
        static __image_end: u8;
    }
    let image_size = core::ptr::addr_of!(__image_end) as usize as u32 - MINIVM_LINK_ADDR;
    let Some(phys_end) = phys_base.checked_add(image_size) else {
        fatal(b"monitor physical range wraps", phys_base, image_size);
    };
    let monitor = (phys_base as u64, phys_end as u64);

    let plat = discovery::discover();
    let boot = read_fdt(fdt_phys, monitor);

    if let Some(uart) = boot.uart {
        unsafe {
            arch::tlbw(
                arch::tlb_entry(va::UART, uart & !0xfff, SIZE_4K, PERM_RW, CACHE_DEVICE),
                tlb::UART,
            );
        }
        console::use_uart(va::UART + (uart & 0xfff));
    }
    console::puts(b"minivm: Hexagon VM (Rust)\n");
    console::field(b"  loaded at       ", phys_base);
    console::field(b"  core revision   ", plat.rev);
    console::field(b"  subsystem base  ", plat.ss_base);

    if plat.ss_base == 0 {
        fatal(b"no config table: cannot find the L2VIC and QTIMER", 0, 0);
    }
    if let Some((start, end)) = boot.monitor_exposed {
        // The guest would take minivm's memory for its own. A
        // /reserved-memory node covering the monitor keeps it off.
        console::field(b"  monitor size    ", image_size);
        console::field(b"  memory node     ", start as u32);
        console::field(b"  memory node end ", end as u32);
        fatal(
            b"guest memory holds minivm; reserve it in /reserved-memory",
            0,
            0,
        );
    }
    unsafe { cache::init(&plat, &boot.caches) };
    // The L2VIC and QTIMER sit a few pages apart in the subsystem block;
    // one 4M page covers both.
    let dev_pa = plat.ss_base & !0x3f_ffff;
    let dev_end = plat.qtimer_base + hwint::QTIMER_SIZE;
    if dev_end - dev_pa > 0x40_0000 {
        fatal(b"subsystem block straddles a 4M boundary", plat.ss_base, 0);
    }
    unsafe {
        arch::tlbw(
            arch::tlb_entry(va::DEVICES, dev_pa, SIZE_4M, PERM_RW, CACHE_DEVICE),
            tlb::DEVICES,
        );
        hwint::init(
            va::DEVICES + (plat.l2vic_base - dev_pa),
            va::DEVICES + (plat.qtimer_base - dev_pa),
            plat.arch,
            &boot.level_lines,
        );
        hwint::init_thread(0);
        // Interrupts on, pcycle counter and PMU running, and the
        // translation and bus settings Linux expects.
        arch::set_syscfg(
            (arch::syscfg() | SYSCFG_GIE | SYSCFG_PCYCLEEN | SYSCFG_PM | SYSCFG_DMT) & !SYSCFG_BQ,
        );
    }

    {
        let mut m = mon::lock();
        m.plat = plat;
        m.phys_base = phys_base;
        m.phys_end = phys_end;
        if plat.jtlb_entries <= mon::FIRST_GUEST_TLB {
            fatal(
                b"TLB size not reported by the platform",
                0,
                plat.jtlb_entries,
            );
        }
        m.tlb_size = plat.jtlb_entries;
        m.cpus[0].started = true;
    }

    let assigned = boot.guests.iter().flatten().fold(0, |t, g| t | g.threads);
    let hthreads = start_secondaries(plat.thread_mask, assigned);
    console::field(b"  hardware threads ", hthreads);

    let (guests, from_hvm) = guest_list(&boot, hthreads);
    check_guests(
        &guests,
        from_hvm,
        hthreads,
        monitor,
        &[
            (plat.l2vic_base, hwint::L2VIC_SIZE),
            (plat.qtimer_base, hwint::QTIMER_SIZE),
        ],
    );

    let mut m = mon::lock();
    m.hthreads = hthreads;
    for (g, cfg) in guests.iter().enumerate() {
        if let Some(cfg) = cfg {
            start_guest(&mut m, g, cfg);
        }
    }
    console::puts(b"minivm: starting guest\n");
    console::end_early();
    m.leave(0);
}

/// The guests to run: those `/hvm` describes, or, without it, one guest that
/// has every hardware thread, all of memory and all of the interrupt lines,
/// loaded where the device tree or the default says. Also says whether they
/// are from `/hvm`.
fn guest_list(boot: &BootInfo, hthreads: u32) -> ([Option<GuestCfg>; MAX_GUESTS], bool) {
    if let Some(error) = boot.guests_error {
        fatal(error, 0, 0);
    }
    if boot.guests.iter().any(Option::is_some) {
        return (boot.guests, true);
    }
    let mut access = AccessMap::new();
    // Everything the fences used to allow: up to the last 32M of 4G.
    let _ = access.add_memory(0, (LEGACY_FENCE_HI as u64 + 1) << 12);
    let mut guests = [None; MAX_GUESTS];
    guests[0] = Some(GuestCfg {
        threads: hthreads,
        entry: boot.guest_entry.unwrap_or(DEFAULT_GUEST_ADDR),
        dtb: boot.dtb,
        access,
        lines: [!0; LINE_WORDS],
    });
    (guests, false)
}

/// The last page of what a guest may map when `/hvm` does not say.
const LEGACY_FENCE_HI: u32 = 0xFE000;

/// Stop unless the guests are a partition of the machine: threads that
/// exist, each in one guest; memory, devices and interrupt lines that
/// belong to one guest each; and nothing that is the monitor's. The single
/// default guest (`from_hvm` false) spans all of memory on purpose, and is
/// kept off the monitor's by the translations, not by its ranges.
fn check_guests(
    guests: &[Option<GuestCfg>; MAX_GUESTS],
    from_hvm: bool,
    hthreads: u32,
    monitor: (u64, u64),
    devices: &[(u32, u32)],
) {
    use minivm_mem::guestmap::Range;
    let monitor = Range::new(monitor.0, monitor.1);
    let mut threads = 0u32;
    let mut lines = [0u32; LINE_WORDS];
    for (g, cfg) in guests.iter().enumerate() {
        let Some(cfg) = cfg else { continue };
        let tag = g as u32;
        if cfg.threads & !hthreads != 0 {
            fatal(
                b"a guest has a hardware thread that is not running",
                tag,
                cfg.threads & !hthreads,
            );
        }
        if cfg.threads & threads != 0 {
            fatal(
                b"a hardware thread is in two guests",
                tag,
                cfg.threads & threads,
            );
        }
        threads |= cfg.threads;
        if monitor.contains(cfg.entry as u64, cfg.entry as u64 + 1) {
            fatal(b"guest entry is inside minivm", tag, cfg.entry);
        }
        if !cfg
            .access
            .holds_memory(cfg.entry as u64, cfg.entry as u64 + 4)
        {
            fatal(b"guest entry is not in the guest's memory", tag, cfg.entry);
        }
        if cfg.dtb != 0 && !cfg.access.holds_memory(cfg.dtb as u64, cfg.dtb as u64 + 40) {
            fatal(
                b"guest device tree is not in the guest's memory",
                tag,
                cfg.dtb,
            );
        }
        // Only the registers the monitor uses are its own: a guest may
        // have the rest of the subsystem block.
        let on_devices = devices.iter().any(|&(base, size)| {
            cfg.access
                .overlaps_range(&Range::new(base as u64, base as u64 + size as u64))
        });
        if from_hvm && (cfg.access.overlaps_range(&monitor) || on_devices) {
            fatal(b"a guest's ranges overlap minivm's own", tag, 0);
        }
        for (other, o) in guests.iter().enumerate().take(g) {
            if o.is_some_and(|o| o.access.overlaps(&cfg.access)) {
                fatal(
                    b"two guests have memory or devices in common",
                    tag,
                    other as u32,
                );
            }
        }
        for (w, &bits) in cfg.lines.iter().enumerate() {
            if bits & lines[w] != 0 {
                fatal(b"an interrupt line is in two guests", tag, bits & lines[w]);
            }
            lines[w] |= bits;
        }
        if from_hvm
            && cfg.lines[(hwint::TIMER_LINE / 32) as usize] & (1 << (hwint::TIMER_LINE % 32)) != 0
        {
            fatal(
                b"the timer's interrupt line is minivm's",
                tag,
                hwint::TIMER_LINE,
            );
        }
        if arch::phys_read32(cfg.entry as u64) == 0 {
            fatal(b"no guest image at its entry", tag, cfg.entry);
        }
        console::field(b"  guest           ", tag);
        console::field(b"    threads       ", cfg.threads);
        console::field(b"    entry         ", cfg.entry);
        console::field(b"    device tree   ", cfg.dtb);
    }
}

/// Make guest `g`: give it its hardware threads and its ranges, and start
/// its virtual CPU 0 on the lowest of the threads, where it begins at the
/// entry with its device tree in r0 and an identity map of the memory it
/// has, which is what Linux expects of its firmware: head.S works out
/// PHYS_OFFSET from where it finds itself running.
fn start_guest(m: &mut mon::Mon, g: usize, cfg: &GuestCfg) {
    let mut guest = Guest::configured(cfg.threads, cfg.access, cfg.lines);
    guest.active = true;
    m.guests[g] = guest;
    for t in (0..MAX_HT).filter(|t| cfg.threads & (1 << t) != 0) {
        m.cpus[t].guest = g as u8;
    }
    let identity = OffsetConfig::new(SIZE_4M as u8, CACHE_MEMORY as u8, false, 0xF, 0);
    let Some(asid) = m.asids.inc(
        identity.0,
        TranslationType::Offset,
        false,
        0,
        mon::VM_IDX + g as u8,
        |_| {},
    ) else {
        fatal(b"no ASID for the guest", g as u32, 0);
    };
    let t0 = cfg.threads.trailing_zeros() as usize;
    m.create_vcpu(
        t0,
        VcpuInit {
            pc: cfg.entry,
            sp: 0,
            arg: cfg.dtb,
            asid,
            usr: THREAD_USR,
            ccr: THREAD_CCR,
            gevb: 0,
        },
    );
    // This thread, the boot thread, runs its virtual CPU as soon as it
    // leaves the monitor; any other has to be woken.
    if t0 != arch::htid() {
        m.wake(t0);
    }
}

/// Hardware threads that have reached `minivm_secondary_main`, for the boot
/// thread to watch without taking the monitor lock: a thread polling the
/// lock in a loop can keep the others from ever getting it.
static THREADS_UP: AtomicU32 = AtomicU32::new(1);

/// How long to wait for the other hardware threads to come up, at most. A
/// guest that is given a thread that never starts cannot run, so it is better
/// to wait for a thread on a loaded host than to give up on it early; the wait
/// ends as soon as they are all up.
const THREAD_START_TIMEOUT_TICKS: u64 = hwint::TIMER_HZ * 5;

/// How long MODECTL has to go without showing another thread before the ones
/// it shows are taken to be all there are.
const THREAD_SETTLE_TICKS: u64 = hwint::TIMER_HZ / 100;

/// Start the other hardware threads and wait for them to reach the idle
/// loop. Returns the mask of threads that are running, this one included.
///
/// The threads in `required`, which `/hvm` gives to guests, are waited for.
/// So are those MODECTL shows as enabled. The configuration table may list
/// threads that do not exist (QEMU's virt machine does), so the rest of
/// `thread_mask` is not.
fn start_secondaries(thread_mask: u32, required: u32) -> u32 {
    let want = thread_mask & ((1 << MAX_HT) - 1) & !1;
    if want == 0 {
        return 1;
    }
    unsafe { arch::start_threads(want) };
    let start = hwint::read_count();
    let (mut expected, mut changed) = (required & want, start);
    loop {
        let now = hwint::read_count();
        // A thread sets its MODECTL bit a moment after `start`, so look again
        // each time round.
        let seen = expected | (arch::modectl() & want);
        if seen != expected {
            (expected, changed) = (seen, now);
        }
        let up = THREADS_UP.load(Ordering::Acquire);
        let settled = up & expected == expected && now - changed >= THREAD_SETTLE_TICKS;
        if settled || now - start >= THREAD_START_TIMEOUT_TICKS {
            return up;
        }
        core::hint::spin_loop();
    }
}

/// Entry for every hardware thread but the boot thread: go idle until a
/// virtual CPU is started here.
#[no_mangle]
pub extern "C" fn minivm_secondary_main() {
    let cpu = arch::htid();
    unsafe { hwint::init_thread(cpu) };
    let mut m = mon::lock();
    m.cpus[cpu].started = true;
    THREADS_UP.fetch_or(1 << cpu, Ordering::Release);
    m.leave(cpu);
}
