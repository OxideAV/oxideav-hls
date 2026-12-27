//! `METHOD=AES-128`: a whole segment under AES-128 in CBC mode with
//! PKCS7 padding (RFC 8216 §4.3.2.4).

use purecrypto::cipher::{Aes128, Cbc};

use crate::hls_error::HlsError;

/// Decrypt a segment in place and take the padding off.
///
/// `iv` is the `IV` attribute of the `EXT-X-KEY`, or the segment's
/// Media Sequence Number as a 128-bit big-endian number (§5.2;
/// [`Key::iv_for`](crate::Key::iv_for) gives either).
///
/// A ciphertext that is empty or not a whole number of 16-byte
/// blocks, or whose last block does not end in PKCS7 padding, is
/// [`HlsError::Decrypt`]: the key or the IV is wrong, or the segment
/// was cut short.
pub fn decrypt_aes128_cbc(
    key: &[u8; 16],
    iv: &[u8; 16],
    mut data: Vec<u8>,
) -> Result<Vec<u8>, HlsError> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(HlsError::Decrypt(
            "ciphertext is not a whole number of AES blocks",
        ));
    }
    Cbc::new(Aes128::new(key), iv)
        .decrypt(&mut data)
        .map_err(|_| HlsError::Decrypt("ciphertext is not a whole number of AES blocks"))?;
    // PKCS7 (RFC 5652 §6.3): the last block ends in n bytes of value n,
    // 1 <= n <= 16.
    let pad = usize::from(data[data.len() - 1]);
    if pad == 0
        || pad > 16
        || data[data.len() - pad..]
            .iter()
            .any(|&b| usize::from(b) != pad)
    {
        return Err(HlsError::Decrypt("bad padding: wrong key or IV"));
    }
    data.truncate(data.len() - pad);
    Ok(data)
}

/// The key of a Key file with `KEYFORMAT="identity"`: "a single packed
/// array of 16 octets in binary format" (§5.1).
pub(crate) fn key_from_file(bytes: &[u8]) -> Result<[u8; 16], HlsError> {
    <[u8; 16]>::try_from(bytes).map_err(|_| HlsError::KeyFile(bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt(key: &[u8; 16], iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        let pad = 16 - plain.len() % 16;
        let mut data = plain.to_vec();
        data.extend(std::iter::repeat_n(pad as u8, pad));
        Cbc::new(Aes128::new(key), iv).encrypt(&mut data).unwrap();
        data
    }

    /// NIST SP 800-38A F.2.1 (CBC-AES128.Encrypt): the cipher itself,
    /// from a published vector.
    #[test]
    fn sp800_38a_vector() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv: [u8; 16] = core::array::from_fn(|i| i as u8);
        let block1_plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let block1_cipher = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        let c = encrypt(&key, &iv, &block1_plain);
        assert_eq!(c.len(), 32, "a full block of padding follows");
        assert_eq!(c[..16], block1_cipher);
        assert_eq!(decrypt_aes128_cbc(&key, &iv, c).unwrap(), block1_plain);
    }

    #[test]
    fn every_padding_length() {
        let key = [7u8; 16];
        let iv = [9u8; 16];
        for len in 0..=48 {
            let plain: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
            let c = encrypt(&key, &iv, &plain);
            assert_eq!(c.len(), (len / 16 + 1) * 16);
            assert_eq!(
                decrypt_aes128_cbc(&key, &iv, c).unwrap(),
                plain,
                "len {len}"
            );
        }
    }

    #[test]
    fn refusals() {
        let key = [7u8; 16];
        let iv = [9u8; 16];
        assert!(matches!(
            decrypt_aes128_cbc(&key, &iv, Vec::new()),
            Err(HlsError::Decrypt(_))
        ));
        assert!(matches!(
            decrypt_aes128_cbc(&key, &iv, vec![0; 17]),
            Err(HlsError::Decrypt(_))
        ));
        // The wrong key leaves no valid padding (for this input).
        let c = encrypt(&key, &iv, b"sixteen byte msg plus some more");
        assert!(matches!(
            decrypt_aes128_cbc(&[8u8; 16], &iv, c.clone()),
            Err(HlsError::Decrypt(_))
        ));
        // The wrong IV only garbles the first block: the length is right.
        let wrong_iv = decrypt_aes128_cbc(&key, &[0u8; 16], c).unwrap();
        assert_eq!(wrong_iv.len(), 31);
        assert_ne!(&wrong_iv[..16], b"sixteen byte msg");
        assert_eq!(&wrong_iv[16..], b" plus some more");

        assert!(key_from_file(&[0; 16]).is_ok());
        assert!(matches!(
            key_from_file(&[0; 15]),
            Err(HlsError::KeyFile(15))
        ));
        assert!(matches!(
            key_from_file(&[0; 32]),
            Err(HlsError::KeyFile(32))
        ));
    }
}
