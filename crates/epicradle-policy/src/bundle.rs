//! Cryptographically authenticated enterprise Cedar policy bundles
//! (asymmetric `Ed25519` signatures and legacy `BLAKE3` keyed MAC) with optional expiration.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::PolicyError;

const BUNDLE_KEY_CONTEXT: &str = "epicradle-policy-bundle-v2";

/// Domain separator at the start of every signed message.
const BUNDLE_DOMAIN: &[u8] = b"epicradle-policy-bundle-v2\0";

/// Cryptographic algorithm authenticating a [`SignedPolicyBundle`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleSignatureAlgorithm {
    /// Symmetric `BLAKE3` keyed MAC (`epicradle-policy-bundle-v2`).
    #[default]
    Blake3Mac,
    /// Asymmetric `Ed25519` signature (admin private key offline; verifying public key pinned on endpoints).
    Ed25519,
}

/// Enterprise policy payload signed by an administrator key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyBundle {
    /// Monotonic bundle version. A verifier that tracks versions rejects older bundles per `key_id`.
    pub version: u32,
    /// Issuing organization / team identifier.
    pub issuer: String,
    /// UTC issuance timestamp.
    pub issued_at: Timestamp,
    /// Optional UTC expiration timestamp after which verification fails closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Additional Cedar policy rules merged on top of built-in guardrails.
    pub cedar_source: String,
    /// When `true`, workspace `.epicradle/policy.cedar` files cannot override or augment this bundle.
    pub locked: bool,
}

/// Authenticated [`PolicyBundle`] with `Ed25519` signature or `BLAKE3` keyed MAC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPolicyBundle {
    /// Inner policy payload.
    pub bundle: PolicyBundle,
    /// Key identifier for rotation & auditing.
    pub key_id: String,
    /// Signature algorithm (`blake3_mac` or `ed25519`).
    #[serde(default)]
    pub algorithm: BundleSignatureAlgorithm,
    /// Lowercase hex digest/signature (`64` hex chars for BLAKE3 MAC; `128` hex chars for Ed25519).
    pub signature_hex: String,
}

/// Generates a fresh `(signing_key_bytes, verifying_key_bytes)` `Ed25519` keypair via OS CSPRNG.
#[must_use]
pub fn generate_ed25519_keypair() -> ([u8; 32], [u8; 32]) {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).expect("OS randomness unavailable");
    let signing = SigningKey::from_bytes(&seed);
    let verifying = signing.verifying_key();
    (signing.to_bytes(), verifying.to_bytes())
}

/// Key material the verifier trusts. The verifier picks the algorithm from this key, never from
/// the bundle, so an attacker cannot downgrade a bundle to a weaker algorithm.
#[derive(Clone, PartialEq, Eq)]
pub enum BundleKey {
    /// Shared secret for the `BLAKE3` keyed MAC.
    Mac(Vec<u8>),
    /// `Ed25519` verifying (public) key.
    Ed25519([u8; 32]),
}

impl std::fmt::Debug for BundleKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mac(_) => f.write_str("BundleKey::Mac(<redacted>)"),
            Self::Ed25519(pk) => write!(f, "BundleKey::Ed25519({})", encode_hex(pk)),
        }
    }
}

impl From<&[u8]> for BundleKey {
    fn from(secret: &[u8]) -> Self {
        Self::Mac(secret.to_vec())
    }
}

impl BundleKey {
    /// Resolves a key spec. The spec is one of:
    ///
    /// - `@/path/to/file`: read the key text from a file;
    /// - `env:NAME`: read the key text from an environment variable;
    /// - `ed25519:<64 hex chars>`: an `Ed25519` verifying key;
    /// - anything else: a shared `BLAKE3` MAC secret.
    pub fn resolve(spec: &str) -> Result<Self, PolicyError> {
        let text = resolve_key_text(spec)?;
        if let Some(hex) = text.strip_prefix("ed25519:") {
            return Ok(Self::Ed25519(decode_hex_array::<32>(hex)?));
        }
        if text.is_empty() {
            return Err(PolicyError::InvalidSignature("empty bundle key".into()));
        }
        Ok(Self::Mac(text.into_bytes()))
    }

    const fn algorithm(&self) -> BundleSignatureAlgorithm {
        match self {
            Self::Mac(_) => BundleSignatureAlgorithm::Blake3Mac,
            Self::Ed25519(_) => BundleSignatureAlgorithm::Ed25519,
        }
    }
}

/// Key material used to sign a bundle.
#[derive(Clone, PartialEq, Eq)]
pub enum BundleSigner {
    /// Shared secret for the `BLAKE3` keyed MAC.
    Mac(Vec<u8>),
    /// `Ed25519` signing key seed.
    Ed25519([u8; 32]),
}

impl std::fmt::Debug for BundleSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BundleSigner(<redacted>)")
    }
}

impl BundleSigner {
    /// Resolves a signing spec: `@file`, `env:NAME`, `ed25519-seed:<64 hex chars>`, or a shared secret.
    pub fn resolve(spec: &str) -> Result<Self, PolicyError> {
        let text = resolve_key_text(spec)?;
        if let Some(hex) = text.strip_prefix("ed25519-seed:") {
            return Ok(Self::Ed25519(decode_hex_array::<32>(hex)?));
        }
        if text.is_empty() {
            return Err(PolicyError::InvalidSignature("empty bundle secret".into()));
        }
        Ok(Self::Mac(text.into_bytes()))
    }

    /// Signs `bundle` under `key_id`.
    pub fn sign(&self, bundle: PolicyBundle, key_id: impl Into<String>) -> SignedPolicyBundle {
        match self {
            Self::Mac(secret) => SignedPolicyBundle::sign(bundle, key_id, secret),
            Self::Ed25519(seed) => SignedPolicyBundle::sign_ed25519(bundle, key_id, seed),
        }
    }
}

fn resolve_key_text(spec: &str) -> Result<String, PolicyError> {
    let raw = if let Some(path) = spec.strip_prefix('@') {
        std::fs::read_to_string(path)?
    } else if let Some(name) = spec.strip_prefix("env:") {
        std::env::var(name).map_err(|_| {
            PolicyError::InvalidSignature(format!("environment variable `{name}` is not set"))
        })?
    } else {
        spec.to_owned()
    };
    Ok(raw.trim().to_owned())
}

impl SignedPolicyBundle {
    /// Signs `bundle` symmetrically under `key_id` using `secret` (`BLAKE3` keyed MAC).
    pub fn sign(bundle: PolicyBundle, key_id: impl Into<String>, secret: &[u8]) -> Self {
        let key_id = key_id.into();
        let msg = canonical_bundle_bytes(&bundle, &key_id, BundleSignatureAlgorithm::Blake3Mac);
        let mac = mac_over(&msg, secret);
        Self {
            bundle,
            key_id,
            algorithm: BundleSignatureAlgorithm::Blake3Mac,
            signature_hex: mac.to_hex().to_string(),
        }
    }

    /// Signs `bundle` asymmetrically under `key_id` using an `Ed25519` private signing key seed.
    pub fn sign_ed25519(
        bundle: PolicyBundle,
        key_id: impl Into<String>,
        signing_key_bytes: &[u8; 32],
    ) -> Self {
        let key_id = key_id.into();
        let signing = SigningKey::from_bytes(signing_key_bytes);
        let msg = canonical_bundle_bytes(&bundle, &key_id, BundleSignatureAlgorithm::Ed25519);
        let sig = signing.sign(&msg);
        Self {
            bundle,
            key_id,
            algorithm: BundleSignatureAlgorithm::Ed25519,
            signature_hex: encode_hex(&sig.to_bytes()),
        }
    }

    /// Verifies `self` against the configured `key` and rejects expired bundles.
    ///
    /// The algorithm comes from `key`. A bundle whose `algorithm` field disagrees with the key is
    /// rejected, so the bundle cannot choose how it is verified. The signature covers the
    /// algorithm, `key_id` and `version`.
    pub fn verify_with(&self, key: &BundleKey) -> Result<(), PolicyError> {
        check_bundle_not_expired(&self.bundle)?;
        if self.algorithm != key.algorithm() {
            return Err(PolicyError::InvalidSignature(format!(
                "bundle claims algorithm {:?} but the configured key is {:?}",
                self.algorithm,
                key.algorithm()
            )));
        }
        let msg = canonical_bundle_bytes(&self.bundle, &self.key_id, key.algorithm());
        match key {
            BundleKey::Mac(secret) => {
                let expected = mac_over(&msg, secret);
                let parsed = blake3::Hash::from_hex(&self.signature_hex).map_err(|e| {
                    PolicyError::InvalidSignature(format!("malformed hex signature: {e}"))
                })?;
                // `blake3::Hash::eq` executes in constant time.
                if parsed == expected {
                    Ok(())
                } else {
                    Err(PolicyError::InvalidSignature(format!(
                        "signature verification failed for key_id `{}`",
                        self.key_id
                    )))
                }
            }
            BundleKey::Ed25519(pk) => {
                let verifying = VerifyingKey::from_bytes(pk).map_err(|e| {
                    PolicyError::InvalidSignature(format!("invalid Ed25519 verifying key: {e}"))
                })?;
                let sig_bytes = decode_hex_array::<64>(&self.signature_hex)?;
                let sig = Signature::from_bytes(&sig_bytes);
                verifying.verify_strict(&msg, &sig).map_err(|_| {
                    PolicyError::InvalidSignature(format!(
                        "Ed25519 signature verification failed for key_id `{}`",
                        self.key_id
                    ))
                })
            }
        }
    }

    /// Verifies a `BLAKE3` MAC bundle against the shared `secret`.
    pub fn verify(&self, secret: &[u8]) -> Result<(), PolicyError> {
        self.verify_with(&BundleKey::Mac(secret.to_vec()))
    }

    /// Strictly verifies an asymmetric `Ed25519` policy bundle against `verifying_key_bytes`
    /// and enforces `expires_at` if present.
    pub fn verify_ed25519(&self, verifying_key_bytes: &[u8; 32]) -> Result<(), PolicyError> {
        self.verify_with(&BundleKey::Ed25519(*verifying_key_bytes))
    }
}

/// Highest bundle `version` accepted per `key_id`, so an old (validly signed) bundle cannot be
/// replayed to roll policy back.
#[derive(Debug, Clone, Default)]
pub struct BundleVersionStore {
    path: Option<PathBuf>,
    highest: BTreeMap<String, u32>,
}

impl BundleVersionStore {
    /// Creates a store that lives only in memory.
    #[must_use]
    pub const fn in_memory() -> Self {
        Self {
            path: None,
            highest: BTreeMap::new(),
        }
    }

    /// Opens (or starts) a store persisted at `path`.
    pub fn open(path: &Path) -> Result<Self, PolicyError> {
        let highest = if path.is_file() {
            serde_json::from_str(&std::fs::read_to_string(path)?)?
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path: Some(path.to_path_buf()),
            highest,
        })
    }

    pub(crate) fn floors(&self) -> impl Iterator<Item = (&str, u32)> {
        self.highest.iter().map(|(k, v)| (k.as_str(), *v))
    }

    pub(crate) fn raise_floor(&mut self, key_id: &str, version: u32) {
        let entry = self.highest.entry(key_id.to_owned()).or_insert(0);
        *entry = (*entry).max(version);
    }

    /// Fails if `signed` is older than the newest bundle already accepted for its key.
    pub fn check(&self, signed: &SignedPolicyBundle) -> Result<(), PolicyError> {
        match self.highest.get(&signed.key_id) {
            Some(&floor) if signed.bundle.version < floor => {
                Err(PolicyError::InvalidSignature(format!(
                    "policy bundle version {} for key_id `{}` is older than the accepted version {floor} (rollback rejected)",
                    signed.bundle.version, signed.key_id
                )))
            }
            _ => Ok(()),
        }
    }

    /// Records `signed` as accepted and persists the new floor.
    pub fn record(&mut self, signed: &SignedPolicyBundle) -> Result<(), PolicyError> {
        let entry = self.highest.entry(signed.key_id.clone()).or_insert(0);
        *entry = (*entry).max(signed.bundle.version);
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, serde_json::to_string_pretty(&self.highest)?)?;
        }
        Ok(())
    }
}

fn check_bundle_not_expired(bundle: &PolicyBundle) -> Result<(), PolicyError> {
    if let Some(exp) = bundle.expires_at
        && Timestamp::now() >= exp
    {
        return Err(PolicyError::InvalidSignature(format!(
            "policy bundle expired at {exp}"
        )));
    }
    Ok(())
}

fn canonical_bundle_bytes(
    bundle: &PolicyBundle,
    key_id: &str,
    algorithm: BundleSignatureAlgorithm,
) -> Vec<u8> {
    fn put_str(msg: &mut Vec<u8>, s: &str) {
        msg.extend_from_slice(&(s.len() as u64).to_le_bytes());
        msg.extend_from_slice(s.as_bytes());
    }
    let mut msg = Vec::with_capacity(192 + bundle.cedar_source.len());
    msg.extend_from_slice(BUNDLE_DOMAIN);
    msg.push(match algorithm {
        BundleSignatureAlgorithm::Blake3Mac => 1,
        BundleSignatureAlgorithm::Ed25519 => 2,
    });
    put_str(&mut msg, key_id);
    msg.extend_from_slice(&bundle.version.to_le_bytes());
    put_str(&mut msg, &bundle.issuer);
    msg.extend_from_slice(&bundle.issued_at.as_second().to_le_bytes());
    msg.push(u8::from(bundle.locked));
    match bundle.expires_at {
        Some(exp) => {
            msg.push(1);
            msg.extend_from_slice(&exp.as_second().to_le_bytes());
        }
        None => msg.push(0),
    }
    put_str(&mut msg, &bundle.cedar_source);
    msg
}

fn mac_over(msg: &[u8], secret: &[u8]) -> blake3::Hash {
    let key = blake3::derive_key(BUNDLE_KEY_CONTEXT, secret);
    blake3::keyed_hash(&key, msg)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_hex_array<const N: usize>(raw: &str) -> Result<[u8; N], PolicyError> {
    let trimmed = raw.trim();
    if trimmed.len() != N * 2 {
        return Err(PolicyError::InvalidSignature(format!(
            "malformed hex signature length {} (expected {})",
            trimmed.len(),
            N * 2
        )));
    }
    let mut out = [0u8; N];
    let bytes = trimmed.as_bytes();
    for i in 0..N {
        let pair = std::str::from_utf8(&bytes[i * 2..i * 2 + 2])
            .map_err(|_| PolicyError::InvalidSignature("non-ASCII hex signature".into()))?;
        out[i] = u8::from_str_radix(pair, 16)
            .map_err(|e| PolicyError::InvalidSignature(format!("malformed hex signature: {e}")))?;
    }
    Ok(out)
}
