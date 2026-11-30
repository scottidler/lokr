//! Crypto settings: AES-256 content methods with header encryption, KDF `num_cycles_power = 19`
//! (7-Zip's default). The crate default of 8 (`AesEncoderOptions::new`) is never written.

use std::fmt;

use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{EncoderConfiguration, EncoderMethod, Password};

use super::error::EngineError;

/// The KDF work factor lokr writes, and the minimum the archive policy accepts.
pub const KDF_NUM_CYCLES_POWER: u8 = 19;

/// An archive password. Never `Debug`-prints its bytes.
#[derive(Clone)]
pub struct ArchiveKey {
    password: Password,
}

impl ArchiveKey {
    pub fn new(password: &str) -> Result<Self, EngineError> {
        if password.is_empty() {
            return Err(EngineError::EmptyPassword);
        }
        Ok(Self {
            password: Password::from(password),
        })
    }

    pub(crate) fn password(&self) -> &Password {
        &self.password
    }
}

impl fmt::Debug for ArchiveKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ArchiveKey(<redacted>)")
    }
}

/// The AES settings of one write. One salt per write, so the derived key is computed once and
/// shared by the new block and the header; a fresh IV for every encrypted stream.
pub(crate) struct WriteCrypto {
    password: Password,
    salt: [u8; 16],
}

impl WriteCrypto {
    pub(crate) fn new(key: &ArchiveKey) -> Self {
        let salt = AesEncoderOptions::new(key.password().clone()).salt;
        Self {
            password: key.password().clone(),
            salt,
        }
    }

    /// Content methods for the next encrypted stream: AES (outermost) over LZMA2. Every write sets
    /// these, including one that only raw-copies, because the writer encrypts the header only when
    /// the content methods contain AES.
    pub(crate) fn content_methods(&self) -> Vec<EncoderConfiguration> {
        let mut aes = AesEncoderOptions::new(self.password.clone());
        aes.salt = self.salt;
        aes.num_cycles_power = KDF_NUM_CYCLES_POWER;
        vec![aes.into(), EncoderConfiguration::new(EncoderMethod::LZMA2)]
    }
}

/// The throwaway password [`forget_derived_key`] derives a key from.
const FORGET_PASSWORD: &str = "lokr-forget";

/// Overwrite sevenz-rust2's cache of the last derived AES key. The crate keeps that key in a
/// private static that nothing zeroes, so after a key is dropped the derived key would outlive it.
/// Encoding one byte under a throwaway password with a KDF power of 0 derives a key whose
/// fingerprint differs from every archive key, and the crate writes it over the cached one in
/// place. The derivation happens when the entry's encoder is built, so the writer is dropped
/// without `finish`: finishing would build the crate's header LZMA encoder, which cannot be
/// turned off and allocates a 64 MiB dictionary.
pub fn forget_derived_key() -> std::io::Result<()> {
    let encode = std::io::Error::other;
    let mut aes = AesEncoderOptions::new(Password::from(FORGET_PASSWORD));
    aes.num_cycles_power = 0;
    let mut writer = sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).map_err(encode)?;
    writer.set_content_methods(vec![aes.into(), EncoderConfiguration::new(EncoderMethod::COPY)]);
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("x"), Some(&b"x"[..]))
        .map_err(encode)?;
    log::debug!("forget_derived_key: the cached derived key was overwritten");
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use sevenz_rust2::encoder_options::EncoderOptions;

    use super::*;

    #[test]
    fn empty_password_is_refused() {
        assert!(matches!(ArchiveKey::new(""), Err(EngineError::EmptyPassword)));
    }

    #[test]
    fn key_debug_is_redacted() {
        let key = ArchiveKey::new("hunter2").unwrap();
        assert_eq!(format!("{key:?}"), "ArchiveKey(<redacted>)");
    }

    #[test]
    fn content_methods_are_aes19_over_lzma2_with_shared_salt_and_fresh_iv() {
        let crypto = WriteCrypto::new(&ArchiveKey::new("pw").unwrap());
        let aes = |methods: &[EncoderConfiguration]| match &methods[0].options {
            Some(EncoderOptions::Aes(options)) => (options.num_cycles_power, options.salt, options.iv),
            _ => panic!("first method is not AES"),
        };
        let first = crypto.content_methods();
        let second = crypto.content_methods();
        assert_eq!(first[0].method.id(), EncoderMethod::ID_AES256_SHA256);
        assert_eq!(first[1].method.id(), EncoderMethod::ID_LZMA2);
        let (power, salt_a, iv_a) = aes(&first);
        let (_, salt_b, iv_b) = aes(&second);
        assert_eq!(power, KDF_NUM_CYCLES_POWER);
        assert_eq!(salt_a, salt_b);
        assert_ne!(iv_a, iv_b);
    }
}
