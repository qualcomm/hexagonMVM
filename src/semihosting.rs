/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! Semihosting console output.
//!
//! The simulator intercepts `trap0(#0)` and handles it as a semihosting
//! request, with the operation in r0 and its argument in r1. This is the
//! monitor's console of last resort, for machines whose device tree names
//! no UART; see `console`. The trap itself is in `semihosting.S`.

extern "C" {
    fn semihost_write0(s: *const u8);
}

/// Write a NUL-terminated string.
pub fn write0(s: &[u8]) {
    assert!(
        s.last() == Some(&0),
        "semihosting write0 requires a terminated string"
    );
    unsafe { semihost_write0(s.as_ptr()) };
}
