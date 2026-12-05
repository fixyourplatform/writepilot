//! The database key: 32 random bytes from the OS, handed to SQLCipher as a raw key.

use std::fmt;

use crate::StoreError;
use crate::sqlite::wipe;

/// Length of the raw SQLCipher key in bytes.
pub const KEY_LEN: usize = 32;

/// A raw 256-bit SQLCipher key. Overwritten on drop; `Debug` never shows it.
pub struct Key([u8; KEY_LEN]);

impl Key {
    /// A new key from the operating system's generator.
    pub fn generate() -> Result<Self, StoreError> {
        let mut bytes = [0u8; KEY_LEN];
        os_random(&mut bytes)?;
        Ok(Key(bytes))
    }

    /// A key from bytes the caller already holds.
    #[must_use]
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Key(bytes)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// `x'<64 hex digits>'` — SQLCipher's raw key form, which skips key derivation. The caller wipes it.
    pub(crate) fn raw_key_text(&self) -> Vec<u8> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = Vec::with_capacity(3 + 2 * KEY_LEN);
        text.extend_from_slice(b"x'");
        for byte in &self.0 {
            text.push(HEX[usize::from(byte >> 4)]);
            text.push(HEX[usize::from(byte & 0x0f)]);
        }
        text.push(b'\'');
        text
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

#[cfg(windows)]
fn os_random(buffer: &mut [u8]) -> Result<(), StoreError> {
    use std::ffi::c_void;

    /// Use the system-preferred generator; no algorithm handle is passed.
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32)
        -> i32;
    }

    let length = u32::try_from(buffer.len()).map_err(|_| StoreError::Random)?;
    // SAFETY: `buffer` is writable for `length` bytes; with BCRYPT_USE_SYSTEM_PREFERRED_RNG the algorithm handle
    // must be null. The return value is an NTSTATUS, 0 meaning success.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buffer.as_mut_ptr(),
            length,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(StoreError::Random)
    }
}

#[cfg(not(windows))]
fn os_random(buffer: &mut [u8]) -> Result<(), StoreError> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buffer))
        .map_err(|_| StoreError::Random)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_key_text_is_sqlciphers_raw_key_form() {
        let mut bytes = [0u8; KEY_LEN];
        bytes[0] = 0xab;
        bytes[31] = 0x0f;
        let sql = String::from_utf8(Key::from_bytes(bytes).raw_key_text()).unwrap();
        assert_eq!(
            sql,
            "x'ab0000000000000000000000000000000000000000000000000000000000000f'"
        );
    }

    #[test]
    fn generated_keys_differ_and_debug_hides_them() {
        let a = Key::generate().unwrap();
        let b = Key::generate().unwrap();
        assert_ne!(a.bytes(), b.bytes());
        assert_ne!(a.bytes(), &[0u8; KEY_LEN]);
        assert_eq!(format!("{a:?}"), "Key(..)");
    }
}
