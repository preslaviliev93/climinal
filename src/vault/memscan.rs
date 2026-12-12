//! Test helper: scans this process's memory for a secret, like a memory dump would. The secret
//! is searched for in masked form (`byte ^ MASK`), so the scanner itself never holds a plain
//! copy that it could then find.

use std::mem::{size_of, zeroed};

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub const MASK: u8 = 0x5A;
const CHUNK: usize = 1 << 20;

/// How many times the secret whose masked bytes are `masked` occurs in committed, readable
/// memory of this process.
#[allow(unsafe_code)]
pub fn count(masked: &[u8]) -> usize {
    assert!(!masked.is_empty());
    let mut buf = vec![0u8; CHUNK + masked.len()];
    let own = (buf.as_ptr() as usize, buf.len());
    // SAFETY: a pseudo handle for this process; never needs closing.
    let process = unsafe { GetCurrentProcess() };
    let mut found = 0;
    let mut addr = 0usize;
    loop {
        // SAFETY: VirtualQuery only writes the struct it is given.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
        let got = unsafe {
            VirtualQuery(
                addr as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        let size = info.RegionSize;
        let readable = info.State == MEM_COMMIT
            && info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
            && info.Protect != 0;
        if readable {
            let mut at = base;
            while at < base + size {
                let want = (base + size - at).min(CHUNK + masked.len() - 1);
                let overlaps_buf = at < own.0 + own.1 && own.0 < at + want;
                if !overlaps_buf {
                    let mut read = 0usize;
                    // SAFETY: ReadProcessMemory copies into `buf` (large enough for `want`)
                    // and fails cleanly on pages that went away meanwhile.
                    let ok = unsafe {
                        ReadProcessMemory(
                            process,
                            at as *const _,
                            buf.as_mut_ptr().cast(),
                            want,
                            &mut read,
                        )
                    };
                    if ok != 0 {
                        found += buf[..read]
                            .windows(masked.len())
                            .filter(|w| w.iter().zip(masked).all(|(b, m)| b ^ MASK == *m))
                            .count();
                    }
                }
                at += CHUNK;
            }
        }
        match base.checked_add(size) {
            Some(next) if next > addr => addr = next,
            _ => break,
        }
    }
    buf.fill(0);
    found
}
