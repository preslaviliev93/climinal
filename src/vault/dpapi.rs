//! Layer 3: Windows DPAPI, user scope. A sealed blob opens only for the same Windows account
//! (on this PC, or wherever the account's DPAPI master keys roam).

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// Extra entropy, so other programs running as the same user can't unseal our blobs by
/// calling `CryptUnprotectData` on them without knowing it.
const ENTROPY: &[u8] = b"climinal/vault/dpapi/v1";

pub fn protect(data: &[u8]) -> std::io::Result<Vec<u8>> {
    call(data, true)
}

pub fn unprotect(data: &[u8]) -> std::io::Result<Vec<u8>> {
    call(data, false)
}

#[allow(unsafe_code)]
fn call(data: &[u8], seal: bool) -> std::io::Result<Vec<u8>> {
    let len = u32::try_from(data.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "blob too large"))?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr().cast_mut(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: `input` and `entropy` point at live buffers of the given lengths that DPAPI only
    // reads; `out` is written by the call and, on success, freed below with LocalFree.
    let ok = unsafe {
        if seal {
            CryptProtectData(
                &input,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: on success DPAPI returns a LocalAlloc'ed buffer of `cbData` bytes in `pbData`.
    let result = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    // SAFETY: the buffer came from DPAPI and is freed exactly once.
    unsafe { LocalFree(out.pbData.cast()) };
    Ok(result)
}
