//! RFC 5869 HKDF-SHA256 & RFC 8439 ChaCha20-Poly1305 AEAD primitives and [`VaultKey`].

use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{Ordering, compiler_fence};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::VaultScope;

/// Optional environment variable overriding the derived master vault key.
pub const KREWOS_VAULT_KEY_ENV: &str = "KREWOS_VAULT_KEY";

/// Minimum length when `KREWOS_VAULT_KEY` is explicitly set in the environment.
pub const MIN_EXPLICIT_VAULT_KEY_LEN: usize = 16;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VaultError {
    #[error("invalid vault configuration: {0}")]
    Config(String),
    #[error("vault encryption failed: {0}")]
    Crypto(String),
    #[error("invalid secret input: {0}")]
    Validation(String),
}

const HMAC_BLOCK_LEN: usize = 64;

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; HMAC_BLOCK_LEN];
    if key.len() > HMAC_BLOCK_LEN {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// RFC 5869 HKDF-SHA256 deriving a 32-byte key.
pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let effective_salt = if salt.is_empty() {
        &[0u8; 32][..]
    } else {
        salt
    };
    let prk = hmac_sha256(effective_salt, ikm);
    let mut t_input = Vec::with_capacity(info.len() + 1);
    t_input.extend_from_slice(info);
    t_input.push(0x01);
    hmac_sha256(&prk, &t_input)
}

#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);

    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for i in 0..8 {
        let offset = i * 4;
        state[4 + i] = u32::from_le_bytes([
            key[offset],
            key[offset + 1],
            key[offset + 2],
            key[offset + 3],
        ]);
    }
    state[12] = counter;
    for i in 0..3 {
        let offset = i * 4;
        state[13 + i] = u32::from_le_bytes([
            nonce[offset],
            nonce[offset + 1],
            nonce[offset + 2],
            nonce[offset + 3],
        ]);
    }

    let mut working = state;
    for _ in 0..10 {
        // Column rounds
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        // Diagonal rounds
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(state[i]).to_le_bytes();
        out[i * 4..(i + 1) * 4].copy_from_slice(&word);
    }
    out
}

fn chacha20_xor(key: &[u8; 32], initial_counter: u32, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (idx, chunk) in data.chunks(64).enumerate() {
        let block = chacha20_block(key, initial_counter.wrapping_add(idx as u32), nonce);
        for (b, k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

/// RFC 8439 Poly1305 MAC using 5 x 26-bit limbs in u64/u128 arithmetic.
fn poly1305_mac(msg: &[u8], key: &[u8; 32]) -> [u8; 16] {
    let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]) as u64;
    let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]) as u64;
    let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]) as u64;
    let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]) as u64;

    let r0 = t0 & 0x03ff_ffff;
    let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03ff_ff03;
    let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03ff_c0ff;
    let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03f0_3fff;
    let r4 = (t3 >> 8) & 0x000f_ffff;

    let s1 = r1 * 5;
    let s2 = r2 * 5;
    let s3 = r3 * 5;
    let s4 = r4 * 5;

    let mut h0: u64 = 0;
    let mut h1: u64 = 0;
    let mut h2: u64 = 0;
    let mut h3: u64 = 0;
    let mut h4: u64 = 0;

    for chunk in msg.chunks(16) {
        let mut block = [0u8; 17];
        block[..chunk.len()].copy_from_slice(chunk);
        block[chunk.len()] = 1;

        let m0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]) as u64;
        let m1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]) as u64;
        let m2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]) as u64;
        let m3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]) as u64;
        let hibit = (block[16] as u64) << 24;

        h0 += m0 & 0x03ff_ffff;
        h1 += ((m0 >> 26) | (m1 << 6)) & 0x03ff_ffff;
        h2 += ((m1 >> 20) | (m2 << 12)) & 0x03ff_ffff;
        h3 += ((m2 >> 14) | (m3 << 18)) & 0x03ff_ffff;
        h4 += (m3 >> 8) | hibit;

        let d0 = (h0 as u128) * (r0 as u128)
            + (h1 as u128) * (s4 as u128)
            + (h2 as u128) * (s3 as u128)
            + (h3 as u128) * (s2 as u128)
            + (h4 as u128) * (s1 as u128);
        let mut d1 = (h0 as u128) * (r1 as u128)
            + (h1 as u128) * (r0 as u128)
            + (h2 as u128) * (s4 as u128)
            + (h3 as u128) * (s3 as u128)
            + (h4 as u128) * (s2 as u128);
        let mut d2 = (h0 as u128) * (r2 as u128)
            + (h1 as u128) * (r1 as u128)
            + (h2 as u128) * (r0 as u128)
            + (h3 as u128) * (s4 as u128)
            + (h4 as u128) * (s3 as u128);
        let mut d3 = (h0 as u128) * (r3 as u128)
            + (h1 as u128) * (r2 as u128)
            + (h2 as u128) * (r1 as u128)
            + (h3 as u128) * (r0 as u128)
            + (h4 as u128) * (s4 as u128);
        let mut d4 = (h0 as u128) * (r4 as u128)
            + (h1 as u128) * (r3 as u128)
            + (h2 as u128) * (r2 as u128)
            + (h3 as u128) * (r1 as u128)
            + (h4 as u128) * (r0 as u128);

        let mut c: u64 = (d0 >> 26) as u64;
        h0 = (d0 as u64) & 0x03ff_ffff;
        d1 += c as u128;
        c = (d1 >> 26) as u64;
        h1 = (d1 as u64) & 0x03ff_ffff;
        d2 += c as u128;
        c = (d2 >> 26) as u64;
        h2 = (d2 as u64) & 0x03ff_ffff;
        d3 += c as u128;
        c = (d3 >> 26) as u64;
        h3 = (d3 as u64) & 0x03ff_ffff;
        d4 += c as u128;
        c = (d4 >> 26) as u64;
        h4 = (d4 as u64) & 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;
    }

    let mut c = h1 >> 26;
    h1 &= 0x03ff_ffff;
    h2 += c;
    c = h2 >> 26;
    h2 &= 0x03ff_ffff;
    h3 += c;
    c = h3 >> 26;
    h3 &= 0x03ff_ffff;
    h4 += c;
    c = h4 >> 26;
    h4 &= 0x03ff_ffff;
    h0 += c * 5;
    c = h0 >> 26;
    h0 &= 0x03ff_ffff;
    h1 += c;

    let mut g0 = h0.wrapping_add(5);
    c = g0 >> 26;
    g0 &= 0x03ff_ffff;
    let mut g1 = h1.wrapping_add(c);
    c = g1 >> 26;
    g1 &= 0x03ff_ffff;
    let mut g2 = h2.wrapping_add(c);
    c = g2 >> 26;
    g2 &= 0x03ff_ffff;
    let mut g3 = h3.wrapping_add(c);
    c = g3 >> 26;
    g3 &= 0x03ff_ffff;
    let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

    let mask = (g4 >> 63).wrapping_sub(1);
    h0 = (h0 & !mask) | (g0 & mask);
    h1 = (h1 & !mask) | (g1 & mask);
    h2 = (h2 & !mask) | (g2 & mask);
    h3 = (h3 & !mask) | (g3 & mask);
    h4 = (h4 & !mask) | (g4 & mask);

    let f0_word = ((h0) | (h1 << 26)) as u32;
    let f1_word = ((h1 >> 6) | (h2 << 20)) as u32;
    let f2_word = ((h2 >> 12) | (h3 << 14)) as u32;
    let f3_word = ((h3 >> 18) | (h4 << 8)) as u32;

    let pad0 = u32::from_le_bytes([key[16], key[17], key[18], key[19]]) as u64;
    let pad1 = u32::from_le_bytes([key[20], key[21], key[22], key[23]]) as u64;
    let pad2 = u32::from_le_bytes([key[24], key[25], key[26], key[27]]) as u64;
    let pad3 = u32::from_le_bytes([key[28], key[29], key[30], key[31]]) as u64;

    let mut acc = (f0_word as u64) + pad0;
    let out0 = (acc as u32).to_le_bytes();
    acc = (f1_word as u64) + pad1 + (acc >> 32);
    let out1 = (acc as u32).to_le_bytes();
    acc = (f2_word as u64) + pad2 + (acc >> 32);
    let out2 = (acc as u32).to_le_bytes();
    acc = (f3_word as u64) + pad3 + (acc >> 32);
    let out3 = (acc as u32).to_le_bytes();

    let mut tag = [0u8; 16];
    tag[0..4].copy_from_slice(&out0);
    tag[4..8].copy_from_slice(&out1);
    tag[8..12].copy_from_slice(&out2);
    tag[12..16].copy_from_slice(&out3);
    tag
}

fn poly1305_aead_tag(aad: &[u8], ciphertext: &[u8], otk: &[u8; 32]) -> [u8; 16] {
    let mut mac_data = Vec::with_capacity(aad.len() + 16 + ciphertext.len() + 16 + 16);
    mac_data.extend_from_slice(aad);
    if !aad.len().is_multiple_of(16) {
        mac_data.resize(mac_data.len() + (16 - (aad.len() % 16)), 0);
    }
    mac_data.extend_from_slice(ciphertext);
    if !ciphertext.len().is_multiple_of(16) {
        mac_data.resize(mac_data.len() + (16 - (ciphertext.len() % 16)), 0);
    }
    mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac_data.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());
    poly1305_mac(&mac_data, otk)
}

/// RFC 8439 ChaCha20-Poly1305 AEAD seal (`ciphertext || tag[16]`).
pub fn aead_chacha20_poly1305_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; 16]) {
    let otk_block = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&otk_block[..32]);
    let ciphertext = chacha20_xor(key, 1, nonce, plaintext);
    let tag = poly1305_aead_tag(aad, &ciphertext, &otk);
    (ciphertext, tag)
}

/// RFC 8439 ChaCha20-Poly1305 AEAD open with constant-time tag verification.
pub fn aead_chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; 16],
) -> Result<Vec<u8>, VaultError> {
    let otk_block = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&otk_block[..32]);
    let expected_tag = poly1305_aead_tag(aad, ciphertext, &otk);
    let mut diff = 0u8;
    for (a, b) in expected_tag.iter().zip(tag.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return Err(VaultError::Crypto("authentication tag mismatch".into()));
    }
    Ok(chacha20_xor(key, 1, nonce, ciphertext))
}

/// 256-bit AEAD master key for the KrewOS Vault. Never prints key bytes in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct VaultKey {
    bytes: [u8; 32],
}

impl fmt::Debug for VaultKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VaultKey([REDACTED])")
    }
}

impl Drop for VaultKey {
    fn drop(&mut self) {
        for byte in &mut self.bytes {
            // SAFETY: `byte` is a valid, aligned, exclusive mutable reference into `self.bytes`.
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}

const VAULT_HKDF_SALT: &[u8] = b"krewos-vault-salt-v1";
const VAULT_HKDF_INFO: &[u8] = b"krewos-vault-chacha20poly1305-v1";
const CIPHERTEXT_PREFIX: &str = "v1:";
static EPHEMERAL_FALLBACK_IKM: OnceLock<[u8; 32]> = OnceLock::new();

impl VaultKey {
    pub fn from_ikm(ikm: &[u8]) -> Self {
        Self {
            bytes: hkdf_sha256_32(VAULT_HKDF_SALT, ikm, VAULT_HKDF_INFO),
        }
    }

    /// Resolve the active Vault master key from environment settings:
    /// 1. `KREWOS_VAULT_KEY` if explicitly set.
    /// 2. `KREWOS_AUTH_PASSWORD_HASH` + `KREWOS_AUTH_ORIGIN`.
    /// 3. Process-ephemeral CSPRNG fallback when auth env vars are unset (e.g. hermetic tests).
    pub fn from_env() -> Self {
        Self::from_lookup(|name| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
    }

    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        if let Some(explicit) = lookup(KREWOS_VAULT_KEY_ENV) {
            return Self::from_ikm(explicit.as_bytes());
        }
        let hash = lookup("KREWOS_AUTH_PASSWORD_HASH").unwrap_or_default();
        let origin = lookup("KREWOS_AUTH_ORIGIN").unwrap_or_default();
        if !hash.is_empty() || !origin.is_empty() {
            let combined = format!("{hash}\0{origin}");
            return Self::from_ikm(combined.as_bytes());
        }
        let fallback = EPHEMERAL_FALLBACK_IKM.get_or_init(|| {
            let mut seed = [0u8; 32];
            if let Err(err) = getrandom::getrandom(&mut seed) {
                tracing::error!(
                    error = %err,
                    "OS CSPRNG unavailable for ephemeral VaultKey fallback; aborting"
                );
                std::process::abort();
            }
            seed
        });
        Self::from_ikm(fallback)
    }

    pub fn validate_env_override<F>(mut lookup: F) -> Result<(), VaultError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        if let Some(explicit) = lookup(KREWOS_VAULT_KEY_ENV)
            && explicit.len() < MIN_EXPLICIT_VAULT_KEY_LEN
        {
            return Err(VaultError::Config(format!(
                "{KREWOS_VAULT_KEY_ENV} must be at least {MIN_EXPLICIT_VAULT_KEY_LEN} characters when set"
            )));
        }
        Ok(())
    }

    fn aad_for(scope: &VaultScope, name: &str) -> Vec<u8> {
        format!("{}\0{}", scope.as_str(), name).into_bytes()
    }

    /// Encrypt `plaintext` bound to `(scope, name)` as `"v1:<base64(nonce || ciphertext || tag)>"`.
    pub fn encrypt(
        &self,
        scope: &VaultScope,
        name: &str,
        plaintext: &str,
    ) -> Result<String, VaultError> {
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| VaultError::Crypto("OS entropy unavailable".into()))?;
        self.encrypt_with_nonce(scope, name, plaintext, &nonce)
    }

    pub fn encrypt_with_nonce(
        &self,
        scope: &VaultScope,
        name: &str,
        plaintext: &str,
        nonce: &[u8; 12],
    ) -> Result<String, VaultError> {
        let aad = Self::aad_for(scope, name);
        let (ciphertext, tag) =
            aead_chacha20_poly1305_seal(&self.bytes, nonce, &aad, plaintext.as_bytes());
        let mut blob = Vec::with_capacity(12 + ciphertext.len() + 16);
        blob.extend_from_slice(nonce);
        blob.extend_from_slice(&ciphertext);
        blob.extend_from_slice(&tag);
        Ok(format!("{CIPHERTEXT_PREFIX}{}", STANDARD.encode(&blob)))
    }

    /// Decrypt `"v1:<base64(nonce || ciphertext || tag)>"` verifying `(scope, name)` AAD.
    pub fn decrypt(
        &self,
        scope: &VaultScope,
        name: &str,
        encoded: &str,
    ) -> Result<String, VaultError> {
        let b64 = encoded
            .strip_prefix(CIPHERTEXT_PREFIX)
            .ok_or_else(|| VaultError::Crypto("unsupported ciphertext version".into()))?;
        let raw = STANDARD
            .decode(b64)
            .map_err(|_| VaultError::Crypto("invalid base64 ciphertext".into()))?;
        if raw.len() < 12 + 16 {
            return Err(VaultError::Crypto("ciphertext truncated".into()));
        }
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&raw[..12]);
        let ciphertext = &raw[12..raw.len() - 16];
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&raw[raw.len() - 16..]);
        let aad = Self::aad_for(scope, name);
        let plain_bytes = aead_chacha20_poly1305_open(&self.bytes, &nonce, &aad, ciphertext, &tag)?;
        String::from_utf8(plain_bytes)
            .map_err(|_| VaultError::Crypto("decrypted secret is not valid UTF-8".into()))
    }
}
