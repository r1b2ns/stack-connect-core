//! The encrypted container of StackConnect's export files, byte-for-byte
//! compatible with the iOS `AccountCrypto`. It wraps `.scexport` (one account)
//! and `.scbackup` (full backup) alike: only the plaintext differs, and this
//! module never looks at it.
//!
//! # Format
//!
//! ```text
//! [4 bytes]  Magic: "SCEX"
//! [1 byte]   Version
//! [4 bytes]  PBKDF2 iterations (u32 big-endian) — v3 only
//! [16 bytes] Random salt
//! [12 bytes] AES-GCM nonce
//! [N bytes]  Ciphertext + GCM tag (16 bytes)
//! ```
//!
//! # Versions
//!
//! - **v1** (`0x01`, legacy, read-only): key =
//!   `HKDF-SHA256(IKM = SHA256(appSalt || password), salt = randomSalt,
//!   info = "StackConnect.Export.v1", L = 32)`.
//! - **v2** (`0x02`, legacy, read-only): key =
//!   `PBKDF2-HMAC-SHA256(password, salt = appSalt || randomSalt, 600_000, 32)`.
//!   The iteration count is *implied* by the constant — it is not stored.
//! - **v3** (`0x03`, current): same KDF as v2, but the iteration count is stored
//!   in the header (so changing the default later does not break older files).
//!
//! [`seal`] always writes v3 with [`PBKDF2_ITERATIONS`] iterations, a fresh
//! 16-byte random salt and a fresh 12-byte random nonce. [`open`] accepts v1,
//! v2 and v3. The header is not authenticated (no AAD), as on iOS.

use aes_gcm::{
    aead::{rand_core::RngCore, Aead, KeyInit, OsRng},
    AeadCore, Aes256Gcm, Key, Nonce,
};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Fixed app-level salt (32 bytes), copied verbatim from the iOS `AccountCrypto`.
/// Mixed with the per-file random salt so decryption requires both the user
/// password AND knowledge of this constant. Not a secret (it ships in every
/// build) — it binds the format to StackConnect. MUST stay identical to iOS.
const APP_SALT: [u8; 32] = [
    0x4A, 0xC7, 0x1E, 0x93, 0xD2, 0x58, 0xBF, 0x06, 0x7D, 0xA4, 0x3B, 0xE1, 0x90, 0xF5, 0x2C, 0x68,
    0x15, 0x87, 0xDA, 0x4F, 0xC3, 0x72, 0xAE, 0x09, 0x5B, 0xE6, 0x31, 0x8C, 0xF0, 0x64, 0xA9, 0x2D,
];

/// Magic prefix identifying a StackConnect export file: ASCII `"SCEX"`.
const MAGIC: &[u8; 4] = b"SCEX";

/// Current (and only written) format version.
const VERSION_V3: u8 = 0x03;
/// Legacy PBKDF2 version with an implied iteration count.
const VERSION_V2: u8 = 0x02;
/// Legacy HKDF version.
const VERSION_V1: u8 = 0x01;

/// HKDF `info` string for v1 key derivation. MUST stay identical to iOS.
const LEGACY_HKDF_INFO: &[u8] = b"StackConnect.Export.v1";

/// PBKDF2 iteration count used by [`seal`] (v3) and implied by v2. MUST stay
/// identical to iOS.
const PBKDF2_ITERATIONS: u32 = 600_000;

/// Highest iteration count [`open`] runs for a v3 header. The header is not
/// authenticated, so without a limit a crafted file could keep a device busy
/// for a very long time. iOS has no limit; every file it writes uses
/// [`PBKDF2_ITERATIONS`].
const MAX_PBKDF2_ITERATIONS: u32 = 10_000_000;

/// Per-file random salt length, in bytes.
const SALT_LEN: usize = 16;
/// AES-GCM nonce length, in bytes.
const NONCE_LEN: usize = 12;
/// AES-GCM authentication tag length, in bytes.
const TAG_LEN: usize = 16;
/// Derived AES-256 key length, in bytes.
const KEY_LEN: usize = 32;

/// Failures opening or sealing a container.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum ContainerError {
    /// The bytes are too short, lack the `"SCEX"` magic, or are otherwise
    /// structurally invalid.
    #[error("invalid export file format: {0}")]
    InvalidFormat(&'static str),

    /// The version byte is not one of the supported versions (v1/v2/v3).
    #[error("unsupported export file version: {0:#04x}")]
    UnsupportedVersion(u8),

    /// AES-GCM authentication failed — wrong password or corrupted file.
    #[error("decryption failed: invalid password or corrupted file")]
    AuthFailure,

    /// AES-GCM refused to encrypt (only for absurd input sizes).
    #[error("encryption failed")]
    EncryptionFailed,
}

/// Decrypts a container with `password` and returns its plaintext.
///
/// # Errors
///
/// - [`ContainerError::InvalidFormat`] when the buffer is too short, lacks the
///   `"SCEX"` magic, or asks for zero or more than [`MAX_PBKDF2_ITERATIONS`]
///   iterations.
/// - [`ContainerError::UnsupportedVersion`] for an unknown version byte.
/// - [`ContainerError::AuthFailure`] when the password is wrong or the file is
///   corrupted (AES-GCM tag mismatch).
pub(crate) fn open(bytes: &[u8], password: &str) -> Result<Vec<u8>, ContainerError> {
    let (magic, rest) = split(bytes, MAGIC.len(), "buffer shorter than header")?;
    let (version, mut rest) = split(rest, 1, "buffer shorter than header")?;
    if magic != MAGIC {
        return Err(ContainerError::InvalidFormat("missing SCEX magic"));
    }
    let version = version[0];

    // The iteration count lives in the header only for v3; v1/v2 imply it.
    let mut iterations = PBKDF2_ITERATIONS;
    if version == VERSION_V3 {
        let (field, after) = split(rest, 4, "truncated v3 iterations field")?;
        iterations = field
            .iter()
            .fold(0u32, |value, byte| (value << 8) | u32::from(*byte));
        if !(1..=MAX_PBKDF2_ITERATIONS).contains(&iterations) {
            return Err(ContainerError::InvalidFormat("iterations out of range"));
        }
        rest = after;
    }

    if rest.len() < SALT_LEN + NONCE_LEN + TAG_LEN {
        return Err(ContainerError::InvalidFormat(
            "truncated salt/nonce/ciphertext",
        ));
    }
    let (salt, rest) = rest.split_at(SALT_LEN);
    let (nonce, ciphertext_and_tag) = rest.split_at(NONCE_LEN);

    let key = match version {
        VERSION_V1 => derive_key_v1(password, salt),
        VERSION_V2 | VERSION_V3 => derive_key_pbkdf2(password, salt, iterations),
        other => return Err(ContainerError::UnsupportedVersion(other)),
    };

    // `aes-gcm` expects ciphertext||tag exactly as iOS lays it out.
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_slice()))
        .decrypt(Nonce::from_slice(nonce), ciphertext_and_tag)
        .map_err(|_| ContainerError::AuthFailure)
}

/// Encrypts `plaintext` with `password` into a v3 container: magic | `0x03` |
/// iterations(u32 BE) | fresh 16-byte salt | fresh 12-byte nonce |
/// ciphertext+tag. The salt and nonce are drawn from the OS CSPRNG ([`OsRng`]).
///
/// # Errors
///
/// [`ContainerError::EncryptionFailed`] when AES-GCM refuses the input.
pub(crate) fn seal(plaintext: &[u8], password: &str) -> Result<Vec<u8>, ContainerError> {
    // Fresh, independent random material per file.
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    seal_with(plaintext, password, PBKDF2_ITERATIONS, &salt, &nonce.into())
}

/// [`seal`] with the iteration count and random material given.
fn seal_with(
    plaintext: &[u8],
    password: &str,
    iterations: u32,
    salt: &[u8; SALT_LEN],
    nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, ContainerError> {
    let key = derive_key_pbkdf2(password, salt, iterations);
    let ciphertext_and_tag = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_slice()))
        .encrypt(Nonce::from_slice(nonce), plaintext)
        .map_err(|_| ContainerError::EncryptionFailed)?;

    let mut out =
        Vec::with_capacity(MAGIC.len() + 1 + 4 + SALT_LEN + NONCE_LEN + ciphertext_and_tag.len());
    out.extend_from_slice(MAGIC);
    out.push(VERSION_V3);
    out.extend_from_slice(&iterations.to_be_bytes());
    out.extend_from_slice(salt);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ciphertext_and_tag);
    Ok(out)
}

/// Splits `len` bytes off the front of `bytes`.
fn split<'a>(
    bytes: &'a [u8],
    len: usize,
    truncated: &'static str,
) -> Result<(&'a [u8], &'a [u8]), ContainerError> {
    bytes
        .split_at_checked(len)
        .ok_or(ContainerError::InvalidFormat(truncated))
}

/// PBKDF2-HMAC-SHA256 with `salt = APP_SALT || random_salt`, producing a 32-byte
/// key. Matches the iOS `deriveKeyPBKDF2`. An empty password is valid (a backup
/// without a password).
fn derive_key_pbkdf2(
    password: &str,
    random_salt: &[u8],
    iterations: u32,
) -> Zeroizing<[u8; KEY_LEN]> {
    let combined_salt = [&APP_SALT[..], random_salt].concat();
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    // `pbkdf2` (RustCrypto) with `Hmac<Sha256>` == `kCCPRFHmacAlgSHA256`.
    pbkdf2::pbkdf2_hmac::<Sha256>(
        password.as_bytes(),
        &combined_salt,
        iterations,
        key.as_mut_slice(),
    );
    key
}

/// v1 (legacy) key derivation: `HKDF-SHA256(IKM = SHA256(APP_SALT || password),
/// salt = random_salt, info = "StackConnect.Export.v1", L = 32)`. Matches the
/// iOS `deriveKeyV1`.
fn derive_key_v1(password: &str, random_salt: &[u8]) -> Zeroizing<[u8; KEY_LEN]> {
    // CryptoKit's HKDF takes the *raw* SHA256 digest as the input key material.
    let ikm = Sha256::new()
        .chain_update(APP_SALT)
        .chain_update(password.as_bytes())
        .finalize();

    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Hkdf::<Sha256>::new(Some(random_salt), &ikm)
        .expand(LEGACY_HKDF_INFO, key.as_mut_slice())
        // HKDF-SHA256 yields up to 255 * 32 bytes; 32 always fits.
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    key
}

#[cfg(test)]
pub(crate) mod testing {
    //! Fixture access shared with the tests of the modules built on top.

    /// The committed `payload.json`, as text.
    pub(crate) const PAYLOAD_JSON: &str = include_str!("../tests/fixtures/scexport/payload.json");
    /// `payload.json` sealed by the iOS app with [`IOS_PASSWORD`].
    pub(crate) const IOS_SCEXPORT: &str =
        include_str!("../tests/fixtures/scexport/ios_scexport_v3.hex");
    pub(crate) const IOS_PASSWORD: &str = "senha-fictícia-ção-日本";

    /// Decodes the lowercase hex of a fixture.
    pub(crate) fn unhex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .trim()
            .chars()
            .map(|c| c.to_digit(16).expect("hex digit") as u8)
            .collect();
        digits.chunks(2).map(|p| (p[0] << 4) | p[1]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{unhex, IOS_PASSWORD, IOS_SCEXPORT, PAYLOAD_JSON};
    use super::*;

    const BACKUP_JSON: &[u8] = br#"{"kind":"stackconnect.backup"}"#;
    /// Low, fast iteration count for tests that are not about the default.
    const FAST: u32 = 1_000;

    fn fast_file() -> Vec<u8> {
        seal_with(b"payload", "pw", FAST, &[7; SALT_LEN], &[9; NONCE_LEN]).unwrap()
    }

    fn replace_iterations(file: &mut [u8], iterations: u32) {
        file[5..9].copy_from_slice(&iterations.to_be_bytes());
    }

    #[test]
    fn opens_a_file_written_by_ios() {
        let plaintext = open(&unhex(IOS_SCEXPORT), IOS_PASSWORD).unwrap();
        assert_eq!(plaintext, PAYLOAD_JSON.as_bytes());
    }

    #[test]
    fn opens_an_ios_backup_without_a_password() {
        let file = unhex(include_str!(
            "../tests/fixtures/scexport/ios_scbackup_v3_empty_password.hex"
        ));
        assert_eq!(open(&file, "").unwrap(), BACKUP_JSON);
        assert_eq!(open(&file, "x"), Err(ContainerError::AuthFailure));
    }

    #[test]
    fn opens_the_legacy_versions() {
        for file in [
            include_str!("../tests/fixtures/scexport/scexport_v1.hex"),
            include_str!("../tests/fixtures/scexport/scexport_v2.hex"),
        ] {
            let file = unhex(file);
            assert_eq!(
                open(&file, "fictional-password").unwrap(),
                PAYLOAD_JSON.as_bytes()
            );
            assert_eq!(open(&file, "wrong"), Err(ContainerError::AuthFailure));
        }
    }

    /// The published vectors of the format description: fixed salt and nonce,
    /// so the whole file must match byte for byte.
    #[test]
    fn seals_the_published_vectors_byte_for_byte() {
        let salt: [u8; SALT_LEN] = std::array::from_fn(|i| i as u8);
        let nonce: [u8; NONCE_LEN] = std::array::from_fn(|i| i as u8 + 0x10);
        let header = "5343455803000927c0000102030405060708090a0b0c0d0e0f101112131415161718191a1b";
        for (password, body) in [
            (
                "",
                "9f9a54d8f2eda63c19673dac6c19897352cb4667113052bbe6eef7c9715e59d81d174e703d58f945a9e9aa252a4e",
            ),
            (
                "correct horse",
                "223afae1adf4cfc3585c7a8c70a2db71c3b0fc942317714b877a537a3c6cd133feac9e178028613ab36875bcaef3",
            ),
        ] {
            let file =
                seal_with(BACKUP_JSON, password, PBKDF2_ITERATIONS, &salt, &nonce).unwrap();
            assert_eq!(file, unhex(&format!("{header}{body}")), "{password:?}");
        }
    }

    #[test]
    fn seal_round_trips_any_bytes_with_fresh_random_material() {
        let plaintext = [0xFF, 0x00, 0xFE]; // not UTF-8
        let first = seal(&plaintext, "pw").unwrap();
        let second = seal(&plaintext, "pw").unwrap();

        assert_eq!(open(&first, "pw").unwrap(), plaintext);
        assert_eq!(first[..9], [b'S', b'C', b'E', b'X', 3, 0, 0x09, 0x27, 0xC0]);
        assert_eq!(first.len(), 37 + plaintext.len() + TAG_LEN);
        assert_ne!(first[9..25], second[9..25], "salt must be fresh");
        assert_ne!(first[25..37], second[25..37], "nonce must be fresh");
    }

    #[test]
    fn an_empty_plaintext_is_the_smallest_file() {
        let file = seal_with(b"", "", FAST, &[1; SALT_LEN], &[2; NONCE_LEN]).unwrap();
        assert_eq!(file.len(), 53);
        assert_eq!(open(&file, "").unwrap(), b"");
        assert!(matches!(
            open(&file[..52], ""),
            Err(ContainerError::InvalidFormat(_))
        ));
    }

    #[test]
    fn honors_the_iteration_count_of_the_header() {
        let mut file = fast_file();
        assert_eq!(open(&file, "pw").unwrap(), b"payload");
        replace_iterations(&mut file, FAST + 1);
        assert_eq!(open(&file, "pw"), Err(ContainerError::AuthFailure));
    }

    #[test]
    fn rejects_an_absurd_iteration_count_before_deriving_the_key() {
        let mut file = fast_file();
        for iterations in [0, MAX_PBKDF2_ITERATIONS + 1, u32::MAX] {
            replace_iterations(&mut file, iterations);
            assert_eq!(
                open(&file, "pw"),
                Err(ContainerError::InvalidFormat("iterations out of range")),
                "{iterations}"
            );
        }
    }

    #[test]
    fn a_damaged_byte_anywhere_after_the_header_is_an_auth_failure() {
        let file = fast_file();
        for index in [9, 25, 37, file.len() - 1] {
            let mut damaged = file.clone();
            damaged[index] ^= 1;
            assert_eq!(
                open(&damaged, "pw"),
                Err(ContainerError::AuthFailure),
                "byte {index}"
            );
        }
    }

    #[test]
    fn every_truncation_fails_without_panicking() {
        let file = fast_file();
        for len in 0..file.len() {
            let error = open(&file[..len], "pw").unwrap_err();
            if len < 53 {
                assert!(
                    matches!(error, ContainerError::InvalidFormat(_)),
                    "{len}: {error}"
                );
            } else {
                assert_eq!(error, ContainerError::AuthFailure, "{len}");
            }
        }
    }

    #[test]
    fn rejects_a_wrong_magic_and_an_unknown_version() {
        let mut file = fast_file();
        file[4] = 0x7F;
        assert_eq!(
            open(&file, "pw"),
            Err(ContainerError::UnsupportedVersion(0x7F))
        );
        file[0] = b'X';
        assert_eq!(
            open(&file, "pw"),
            Err(ContainerError::InvalidFormat("missing SCEX magic"))
        );
    }
}
