/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! Conversion of a translation result to the hardware TLB format.

use crate::guestmap::AccessMap;
use minivm_types::pmap::PAGE_BITS;
use minivm_types::tlb::{mapped_phys_range, TlbEntry};
use minivm_types::translate::Translation;

pub fn tlbfmt_from_translation(
    trans: Translation,
    va: u32,
    asid: u32,
    max_page_size: u8,
    extended_pa: bool,
) -> u64 {
    TlbEntry::from_translation(trans, va, asid as u8, max_page_size, extended_pa).0
}

/// Confine a translation to what the guest may reach (`access`) and keep it
/// clear of the `protected` byte ranges.
///
/// A large page is only as usable as all of it: one that reaches a
/// protected range, or that no single range of `access` holds, is cut down,
/// a size at a time, until the page holding the faulting address is clear
/// of them, so a guest keeps the memory beside a protected range. Where even
/// that 4K page is not, the result is `Translation::BAD`.
pub fn confine(
    trans: Translation,
    max_size: u8,
    access: &AccessMap,
    protected: &[(u64, u64)],
) -> Translation {
    if trans.is_bad() {
        return trans;
    }
    let mut t = if trans.size() > max_size {
        trans.with_size(max_size)
    } else {
        trans
    };
    loop {
        let (start, stop) = mapped_phys_range(t, max_size);
        let clear =
            access.permits(start, stop) && !protected.iter().any(|p| start < p.1 && p.0 < stop);
        if clear {
            return t;
        }
        if t.size() == 0 {
            return Translation::BAD;
        }
        t = t.with_size(t.size() - 1);
    }
}

/// How many 4K pages the byte range [va, va + bytes) touches.
pub fn pages_spanned(va: u32, bytes: u32) -> u64 {
    if bytes == 0 {
        return 0;
    }
    let first = (va >> PAGE_BITS) as u64;
    let last = (va as u64 + bytes as u64 - 1) >> PAGE_BITS;
    last - first + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything below 4G, the whole of what a 32-bit guest can name.
    fn everything() -> AccessMap {
        let mut m = AccessMap::new();
        m.add_memory(0, 1 << 32).unwrap();
        m
    }

    /// Page numbers `lo..=hi`, as the fences used to be written.
    fn pages(lo: u64, hi: u64) -> AccessMap {
        let mut m = AccessMap::new();
        m.add_memory(lo << PAGE_BITS, (hi + 1) << PAGE_BITS)
            .unwrap();
        m
    }

    fn large(pn: u32, size: u8) -> Translation {
        Translation(0).with_pn(pn).with_size(size).with_xwru(0xf)
    }

    #[test]
    fn confine_keeps_a_clear_page() {
        let t = large(0x88c00, 5);
        assert_eq!(confine(t, 6, &everything(), &[]), t);
    }

    #[test]
    fn confine_cuts_a_page_around_the_monitor() {
        // Monitor image at 0x88f00000; the 4M page [0x88c00000, 0x89000000)
        // is cut until it holds only the faulting page, at 0x88e00000.
        let monitor = (0x88f0_0000u64, 0x8900_0000u64);
        let t = confine(large(0x88e00, 5), 6, &everything(), &[monitor]);
        assert_eq!(t.size(), 4); // 1M: [0x88e00000, 0x88f00000)
        assert_eq!(mapped_phys_range(t, 6), (0x88e0_0000, 0x88f0_0000));
    }

    #[test]
    fn confine_refuses_the_protected_page_itself() {
        let monitor = (0x88f0_0000u64, 0x8900_0000u64);
        assert!(confine(large(0x88f00, 5), 6, &everything(), &[monitor]).is_bad());
        assert!(confine(large(0x88f80, 0), 6, &everything(), &[monitor]).is_bad());
    }

    /// The QCS6490 CDSP: a 4M window, 0x0a000000-0x0a400000, holds the
    /// monitor's L2VIC and QTIMER and the guest's own devices (the clock
    /// controller and the PLL).
    #[test]
    fn confine_leaves_the_guest_the_devices_beside_the_monitors() {
        let l2vic = (0x0a39_0000u64, 0x0a39_1000u64);
        let qtimer = (0x0a3a_0000u64, 0x0a3a_2000u64);
        let protected = [l2vic, qtimer];
        let page = |pa: u64| {
            Translation(0)
                .with_pn((pa >> 12) as u32)
                .with_size(0)
                .with_xwru(0xf)
        };

        // The clock controller, its RCG and the PLL are the guest's.
        for pa in [0x0a34_0000u64, 0x0a34_1000, 0x0a00_1000] {
            let t = confine(page(pa), 6, &everything(), &protected);
            assert!(!t.is_bad(), "{pa:#x}");
            assert_eq!(t.pn(), (pa >> 12) as u32);
        }
        // The monitor's registers are not, down to the last page of each.
        for pa in [0x0a39_0000u64, 0x0a3a_0000, 0x0a3a_1000] {
            assert!(
                confine(page(pa), 6, &everything(), &protected).is_bad(),
                "{pa:#x}"
            );
        }
        // A page of the L2VIC's block that the monitor does not use is the guest's.
        assert!(!confine(page(0x0a39_1000), 6, &everything(), &protected).is_bad());
        // A 4M page over all of it is cut down until it holds only the
        // faulting page, which is clear: the guest does not get the monitor's.
        let big = Translation(0).with_pn(0x0a340).with_size(5).with_xwru(0xf);
        let t = confine(big, 6, &everything(), &protected);
        assert!(!t.is_bad());
        let (start, stop) = mapped_phys_range(t, 6);
        assert!(start <= 0x0a34_0000 && 0x0a34_1000 <= stop);
        assert!(protected.iter().all(|p| stop <= p.0 || start >= p.1));
    }

    #[test]
    fn confine_cuts_a_page_at_a_fence() {
        let t = confine(large(0xfe000, 5), 6, &pages(0, 0xfe000), &[]);
        assert_eq!(t.size(), 0);
        assert!(confine(large(0xfe001, 0), 6, &pages(0, 0xfe000), &[]).is_bad());
        // Below the lower fence, too.
        assert!(confine(large(0x0ff, 0), 6, &pages(0x100, 0xfe000), &[]).is_bad());
    }

    #[test]
    fn confine_cuts_a_large_page_to_the_range_that_holds_it() {
        // A guest with 1M at 0xb0000000: its 4M identity page there is cut
        // to the 1M it owns, not refused.
        let mut access = AccessMap::new();
        access.add_memory(0xb000_0000, 0xb010_0000).unwrap();
        let t = confine(large(0xb0000, 5), 6, &access, &[]);
        assert_eq!(mapped_phys_range(t, 6), (0xb000_0000, 0xb010_0000));
        // The memory next door belongs to someone else.
        assert!(confine(large(0xb0100, 0), 6, &access, &[]).is_bad());
        assert!(confine(large(0xaffff, 0), 6, &access, &[]).is_bad());
    }

    #[test]
    fn confine_gives_nothing_to_a_guest_with_no_ranges() {
        assert!(confine(large(0xa0000, 0), 6, &AccessMap::new(), &[]).is_bad());
    }

    #[test]
    fn confine_clamps_to_the_core_page_size() {
        assert_eq!(confine(large(0x10000, 6), 5, &everything(), &[]).size(), 5);
    }

    #[test]
    fn pages_spanned_counts_bytes() {
        assert_eq!(pages_spanned(0x1000, 0), 0);
        assert_eq!(pages_spanned(0x1000, 1), 1);
        assert_eq!(pages_spanned(0x1000, 0x1000), 1);
        assert_eq!(pages_spanned(0x1000, 0x1001), 2);
        assert_eq!(pages_spanned(0x1fff, 2), 2);
        assert_eq!(pages_spanned(0x1800, 0x1000), 2);
        assert_eq!(pages_spanned(0xffff_f000, 0x1000), 1);
        assert_eq!(pages_spanned(0xffff_f000, 0x2000), 2);
    }

    #[test]
    fn formats_basic_mapping() {
        let trans = Translation(0)
            .with_pn(0x100)
            .with_size(0)
            .with_xwru(0xf)
            .with_cccc(7);
        let entry = TlbEntry(tlbfmt_from_translation(trans, 0x10_0000, 5, 6, false));
        assert!(entry.is_valid());
        assert_eq!(entry.asid(), 5);
        assert_eq!(entry.permissions(), 0xf);
        assert_eq!(entry.cache(), 7);
    }

    #[test]
    fn rejects_mapping_without_access() {
        let trans = Translation(0).with_pn(0x100).with_xwru(1);
        assert_eq!(tlbfmt_from_translation(trans, 0, 5, 6, false), 0);
    }

    #[test]
    fn clamps_oversized_mapping() {
        let trans = Translation(0).with_pn(0x100).with_size(9).with_xwru(0xf);
        let entry = TlbEntry(tlbfmt_from_translation(trans, 0, 3, 6, false));
        assert_eq!(entry.size(), 6);
    }
}
