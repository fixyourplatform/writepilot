//! The key on disk: a `CryptProtectData` blob of the current Windows user (DPAPI), no UI.
//!
//! Three functions declared by hand so the crate needs no `windows` crate.

use std::ffi::c_void;
use std::ptr;

use crate::StoreError;
use crate::key::{KEY_LEN, Key};
use crate::sqlite::wipe;

#[repr(C)]
struct DataBlob {
    len: u32,
    data: *mut u8,
}

/// Fail instead of showing any prompt.
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
/// ERROR_INVALID_DATA, used when a blob decrypts to something that is not a key.
const ERROR_INVALID_DATA: u32 = 13;

/// Optional entropy that marks the blob as this key's. It is a constant in the binary, so it only keeps the blob
/// apart from other DPAPI data; it does not protect the key from other programs of the same user, which can read
/// the constant too. Protection against other Windows users is DPAPI's own.
const ENTROPY: &[u8] = b"WritePilot personalization database key v1";

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description: *mut *mut u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn GetLastError() -> u32;
}

fn entropy() -> DataBlob {
    // CryptProtectData only reads the entropy; the cast to *mut follows the C struct.
    DataBlob {
        len: ENTROPY.len() as u32,
        data: ENTROPY.as_ptr().cast_mut(),
    }
}

/// Encrypts `secret` for the current user.
pub(crate) fn protect(secret: &[u8]) -> Result<Vec<u8>, StoreError> {
    let len = u32::try_from(secret.len()).map_err(|_| StoreError::TooLong)?;
    let input = DataBlob {
        len,
        data: secret.as_ptr().cast_mut(),
    };
    let entropy = entropy();
    let mut output = DataBlob {
        len: 0,
        data: ptr::null_mut(),
    };
    // SAFETY: the input and entropy blobs point at readable memory of their stated lengths and are only read; no
    // description, no reserved pointer, no prompt; `output` is a valid out struct that the call fills with a
    // LocalAlloc buffer on success.
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            &entropy,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        // SAFETY: no other call happened since the failure on this thread.
        return Err(StoreError::Protect(unsafe { GetLastError() }));
    }
    // SAFETY: on success `output.data` points at `output.len` bytes the call allocated with LocalAlloc; they are
    // copied and the buffer freed once.
    let blob = unsafe {
        let blob = std::slice::from_raw_parts(output.data, output.len as usize).to_vec();
        LocalFree(output.data.cast());
        blob
    };
    Ok(blob)
}

/// Decrypts `blob` for the current user. The error is the Windows error code.
pub(crate) fn unprotect(blob: &[u8]) -> Result<Vec<u8>, u32> {
    let len = u32::try_from(blob.len()).map_err(|_| ERROR_INVALID_DATA)?;
    let input = DataBlob {
        len,
        data: blob.as_ptr().cast_mut(),
    };
    let entropy = entropy();
    let mut output = DataBlob {
        len: 0,
        data: ptr::null_mut(),
    };
    // SAFETY: as in `protect`; the description out pointer is null, so none is allocated.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            &entropy,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        // SAFETY: no other call happened since the failure on this thread.
        return Err(unsafe { GetLastError() });
    }
    // SAFETY: on success `output.data` points at `output.len` writable bytes allocated with LocalAlloc; they are
    // copied, overwritten (they hold the secret) and freed once.
    let secret = unsafe {
        let plain = std::slice::from_raw_parts_mut(output.data, output.len as usize);
        let secret = plain.to_vec();
        wipe(plain);
        LocalFree(output.data.cast());
        secret
    };
    Ok(secret)
}

/// The key file's contents for `key`.
pub(crate) fn protect_key(key: &Key) -> Result<Vec<u8>, StoreError> {
    protect(key.bytes())
}

/// The key inside a key file, or the Windows error code when the blob does not open for this user.
pub(crate) fn unprotect_key(blob: &[u8]) -> Result<Key, u32> {
    let mut secret = unprotect(blob)?;
    let key = <[u8; KEY_LEN]>::try_from(secret.as_slice())
        .map(Key::from_bytes)
        .map_err(|_| ERROR_INVALID_DATA);
    wipe(&mut secret);
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_blob_is_not_the_secret() {
        let secret = *b"0123456789abcdef0123456789abcdef";
        let blob = protect(&secret).unwrap();
        assert!(blob.len() > secret.len());
        assert!(!blob.windows(secret.len()).any(|w| w == secret));
        assert_eq!(unprotect(&blob).unwrap(), secret.to_vec());
    }

    #[test]
    fn a_flipped_byte_does_not_decrypt() {
        let blob = protect(b"0123456789abcdef0123456789abcdef").unwrap();
        let mut bad = blob.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert!(unprotect(&bad).is_err());
    }

    #[test]
    fn a_blob_of_the_wrong_length_is_not_a_key() {
        let blob = protect(b"short").unwrap();
        assert_eq!(unprotect_key(&blob).unwrap_err(), ERROR_INVALID_DATA);
    }
}
