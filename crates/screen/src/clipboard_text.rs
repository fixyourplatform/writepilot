//! Bounded decoding of the memory-backed CF_UNICODETEXT payload.

pub(crate) const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

pub(crate) fn decode_text(bytes: &[u8]) -> Option<String> {
    // Reject oversized allocations, including padding, before building any owned text.
    // Keep the whole bounded string for the core secret heuristic; truncating first
    // could turn a long marked/token-like payload into apparently ordinary prose.
    if bytes.len() > MAX_CLIPBOARD_BYTES || bytes.len() % 2 != 0 {
        return None;
    }
    let units = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
    let end = units.clone().position(|unit| unit == 0)?;
    let units: Vec<u16> = units.take(end).collect();
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(units: impl IntoIterator<Item = u16>) -> Vec<u8> {
        units.into_iter().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn oversized_clipboard_is_refused_before_decoding() {
        let mut bytes = vec![0; MAX_CLIPBOARD_BYTES + 2];
        bytes[..4].copy_from_slice(&[b'o', 0, b'k', 0]);
        assert!(decode_text(&bytes).is_none());
    }

    #[test]
    fn malformed_payload_has_no_partial_context() {
        assert!(decode_text(&[b'a', 0]).is_none(), "no NUL terminator");
        assert!(decode_text(&[b'a', 0, 0]).is_none(), "odd byte length");
        assert!(decode_text(&[]).is_none());
    }

    #[test]
    fn bounded_unicode_and_allocator_padding_are_supported() {
        let units: Vec<u16> = "Привет 🦀".encode_utf16().chain([0, 0xffff]).collect();
        assert_eq!(decode_text(&payload(units)), Some("Привет 🦀".into()));
        assert_eq!(decode_text(&payload([0xd83e, 0xdd80, 0])), Some("🦀".into()));
        assert_eq!(decode_text(&payload([0xd800, b'a' as u16, 0])), Some("�a".into()));
    }

    #[test]
    fn maximum_allocation_and_empty_text_have_bounded_results() {
        let mut bytes = payload(std::iter::repeat_n(b'a' as u16, MAX_CLIPBOARD_BYTES / 2));
        bytes[MAX_CLIPBOARD_BYTES - 2..].fill(0);
        assert_eq!(decode_text(&bytes).unwrap().chars().count(), MAX_CLIPBOARD_BYTES / 2 - 1);
        assert_eq!(decode_text(&[0, 0]), Some(String::new()));
    }
}
