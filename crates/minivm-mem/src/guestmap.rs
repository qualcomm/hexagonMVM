/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! What one guest may reach: the physical ranges of its memory and of its
//! devices.
//!
//! Every translation the monitor installs for a guest is confined to its
//! map, and so is every page-table walk, so a guest cannot map, or make the
//! monitor read, anything outside it. With more than one guest, the maps of
//! different guests do not overlap (`AccessMap::overlaps`), which is what
//! keeps them apart.

/// Ranges of each kind a guest may have.
pub const MAX_RANGES: usize = 8;

/// A physical byte range, `start` inclusive and `end` exclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}

impl Range {
    pub const EMPTY: Range = Range { start: 0, end: 0 };

    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    pub const fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// Whether `[start, end)` is entirely inside.
    pub const fn contains(&self, start: u64, end: u64) -> bool {
        start >= self.start && end <= self.end && start < end
    }

    pub const fn overlaps(&self, other: &Range) -> bool {
        !self.is_empty() && !other.is_empty() && self.start < other.end && other.start < self.end
    }
}

/// Why a range was not added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddError {
    /// `start >= end`.
    Empty,
    /// The guest has `MAX_RANGES` of this kind already.
    Full,
}

/// The physical memory and device ranges of one guest.
#[derive(Clone, Copy, Debug)]
pub struct AccessMap {
    memory: [Range; MAX_RANGES],
    mmio: [Range; MAX_RANGES],
    n_memory: usize,
    n_mmio: usize,
}

impl Default for AccessMap {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessMap {
    pub const fn new() -> Self {
        Self {
            memory: [Range::EMPTY; MAX_RANGES],
            mmio: [Range::EMPTY; MAX_RANGES],
            n_memory: 0,
            n_mmio: 0,
        }
    }

    /// Add a range of RAM, which may also hold the guest's page tables.
    pub fn add_memory(&mut self, start: u64, end: u64) -> Result<(), AddError> {
        if start >= end {
            return Err(AddError::Empty);
        }
        if self.n_memory == MAX_RANGES {
            return Err(AddError::Full);
        }
        self.memory[self.n_memory] = Range::new(start, end);
        self.n_memory += 1;
        Ok(())
    }

    /// Add a range of device registers, which the guest may map but whose
    /// contents the monitor never reads on its behalf.
    pub fn add_mmio(&mut self, start: u64, end: u64) -> Result<(), AddError> {
        if start >= end {
            return Err(AddError::Empty);
        }
        if self.n_mmio == MAX_RANGES {
            return Err(AddError::Full);
        }
        self.mmio[self.n_mmio] = Range::new(start, end);
        self.n_mmio += 1;
        Ok(())
    }

    pub fn memory(&self) -> &[Range] {
        &self.memory[..self.n_memory]
    }

    pub fn mmio(&self) -> &[Range] {
        &self.mmio[..self.n_mmio]
    }

    /// Whether the guest may map all of `[start, end)`: it is inside one of
    /// its ranges.
    pub fn permits(&self, start: u64, end: u64) -> bool {
        self.memory()
            .iter()
            .chain(self.mmio())
            .any(|r| r.contains(start, end))
    }

    /// Whether `[start, end)` is inside the guest's RAM, where the monitor
    /// may read its page tables.
    pub fn holds_memory(&self, start: u64, end: u64) -> bool {
        self.memory().iter().any(|r| r.contains(start, end))
    }

    /// Whether any of the guest's ranges overlaps `range`.
    pub fn overlaps_range(&self, range: &Range) -> bool {
        self.memory()
            .iter()
            .chain(self.mmio())
            .any(|r| r.overlaps(range))
    }

    /// Whether any range of this map overlaps any range of `other`.
    pub fn overlaps(&self, other: &AccessMap) -> bool {
        self.memory()
            .iter()
            .chain(self.mmio())
            .any(|r| other.overlaps_range(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> AccessMap {
        let mut m = AccessMap::new();
        m.add_memory(0xa000_0000, 0xa100_0000).unwrap();
        m.add_mmio(0x1000_0000, 0x1000_1000).unwrap();
        m
    }

    #[test]
    fn permits_only_what_one_range_holds() {
        let m = map();
        assert!(m.permits(0xa000_0000, 0xa100_0000));
        assert!(m.permits(0xa000_1000, 0xa000_2000));
        assert!(m.permits(0x1000_0000, 0x1000_1000));
        // Past either end, or straddling one.
        assert!(!m.permits(0xa000_0000, 0xa100_0001));
        assert!(!m.permits(0x9fff_f000, 0xa000_1000));
        assert!(!m.permits(0xa0ff_f000, 0xa100_1000));
        // Nothing, or nothing in common.
        assert!(!m.permits(0xb000_0000, 0xb000_1000));
        assert!(!m.permits(0xa000_1000, 0xa000_1000));
    }

    #[test]
    fn adjacent_ranges_do_not_join() {
        // A page is only usable if one range holds all of it.
        let mut m = AccessMap::new();
        m.add_memory(0x1000, 0x2000).unwrap();
        m.add_memory(0x2000, 0x3000).unwrap();
        assert!(m.permits(0x1000, 0x2000));
        assert!(m.permits(0x2000, 0x3000));
        assert!(!m.permits(0x1000, 0x3000));
    }

    #[test]
    fn page_tables_are_read_from_ram_only() {
        let m = map();
        assert!(m.holds_memory(0xa000_0000, 0xa000_0008));
        assert!(!m.holds_memory(0x1000_0000, 0x1000_0008));
    }

    #[test]
    fn overlap_is_symmetric_and_ignores_touching() {
        let a = map();
        let mut b = AccessMap::new();
        b.add_memory(0xa100_0000, 0xa200_0000).unwrap();
        assert!(!a.overlaps(&b));
        assert!(!b.overlaps(&a));
        b.add_mmio(0x1000_0800, 0x1000_2000).unwrap();
        assert!(a.overlaps(&b));
        assert!(b.overlaps(&a));
    }

    #[test]
    fn a_device_range_overlaps_memory_of_another() {
        let a = map();
        let mut b = AccessMap::new();
        b.add_memory(0x0fff_f000, 0x1000_0100).unwrap();
        assert!(a.overlaps(&b));
    }

    #[test]
    fn empty_and_surplus_ranges_are_refused() {
        let mut m = AccessMap::new();
        assert_eq!(m.add_memory(5, 5), Err(AddError::Empty));
        assert_eq!(m.add_mmio(6, 5), Err(AddError::Empty));
        for i in 0..MAX_RANGES as u64 {
            m.add_memory(i * 0x1000, i * 0x1000 + 0x800).unwrap();
        }
        assert_eq!(m.add_memory(0x10_0000, 0x10_1000), Err(AddError::Full));
        // The other kind has room of its own.
        assert!(m.add_mmio(0x10_0000, 0x10_1000).is_ok());
    }

    #[test]
    fn an_empty_map_permits_nothing() {
        let m = AccessMap::new();
        assert!(!m.permits(0, 0x1000));
        assert!(!m.overlaps(&map()));
    }
}
