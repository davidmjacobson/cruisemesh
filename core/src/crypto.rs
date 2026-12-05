//! Message sealing (DESIGN.md §6.3): sign-then-seal, no bespoke crypto.
//!
//! 1. The plaintext payload is signed with the sender's Ed25519 key, and the
//!    sender's public key is embedded so the recipient can identify *and*
//!    verify the sender without any separate lookup. From envelope version 2
//!    the signature covers a domain-separated, length-framed transcript that
//!    also names the **recipient's X25519 public key** (see
//!    [`SignatureBinding`]), not the bare payload: a signed body is then only
//!    valid inside an envelope addressed to the key it was written for.
//! 2. The signed body is padded to the next 256-byte bucket (so relays can't
//!    distinguish a short "ok" from a long paragraph by ciphertext length).
//! 3. The padded body is encrypted to the recipient's X25519 key with a
//!    fresh, one-time ephemeral sender keypair (forward secrecy against a
//!    later-compromised sender key; DESIGN.md §6.3 explicitly does *not*
//!    ratchet -- see that section for why). This uses RustCrypto's
//!    `crypto_box` crate: a pure-Rust, Cure53-audited implementation of
//!    NaCl/libsodium's `crypto_box` (X25519 + XSalsa20-Poly1305), i.e. the
//!    same vetted construction DESIGN.md §6.1 calls for ("use libsodium
//!    primitives whole, via maintained bindings"), without pulling in an
//!    actual C libsodium build (a much larger, autotools-based cross-compile
//!    surface than `rusqlite`'s bundled SQLite amalgamation).
//!
//! The sealed envelope on the wire is `version(1) || ephemeral_pubkey(32) ||
//! nonce(24) || ciphertext+tag`. The leading version byte is DESIGN.md §6.3's
//! upgrade hook: a future ratchet/PQ envelope bumps it, and old clients fail
//! closed on envelopes they can't correctly open instead of misparsing them.
//! This is a from-scratch construction, not a byte-for-byte
//! reimplementation of libsodium's `crypto_box_seal` (which derives its
//! nonce from the two public keys to save 24 bytes on the wire) -- here a
//! nonce is generated fresh per message instead, which is simpler and
//! equally secure since the sender key is already one-time-use.
//!
//! ## Why version 2 exists: surreptitious forwarding
//!
//! A version-1 signature covers only the payload, so the signed body
//! `sender_sign_pk || signature || payload` says nothing about who it was for.
//! Bob, holding a message Alice sealed to him, could keep that body verbatim,
//! seal it to Carol's public key, and Carol would open a message that verifies
//! as Alice's -- and, because a pairwise body's `chat_id` is Alice's own id,
//! `DELIVER-01` files it in Alice's thread. Version 2 signs
//! `frame(domain) || frame(recipient_agree_pk) || sender_sign_pk ||
//! frame(payload)` and the opener rebuilds that transcript from *its own*
//! public key, so the re-sealed body fails with
//! [`CoreError::SignatureInvalid`]. The group seal ([`crate::groups`]) uses a
//! distinct domain bound to the group id, so no signed body is valid in both
//! a pairwise and a group envelope.
//!
//! ## Rollout: open both, seal the old one for one release
//!
//! This build *opens* versions 1 and 2 and *seals* [`SEAL_ENVELOPE_VERSION`].
//! A build that predates version 2 cannot open it -- it fails closed, so the
//! envelope looks foreign and is carried rather than delivered -- which for a
//! family messenger is a lost message, the failure DESIGN.md §6.3 refuses a
//! flag day over. So the seal side flips to version 2 in a later release, once
//! the field fleet opens it. [`SEAL_BOUND_SIGNATURE`] is the whole flip: it
//! drives both [`SEAL_ENVELOPE_VERSION`] and the group seal version in
//! [`crate::groups`]. Until then, and until the legacy open path below is
//! removed, a version-1 body can still be forwarded in the way described
//! above. Both remaining steps are tracked in issue #497.
//!
//! ## Version 3: hybrid post-quantum key establishment
//!
//! Versions 1 and 2 agree their one-time key with X25519 alone, and relays
//! store the ciphertext. A future quantum computer could therefore recover a
//! message harvested today. Version 3 adds ML-KEM-1024 (FIPS 203) beside the
//! X25519 exchange, so the message key stays secret unless *both* are broken.
//!
//! ```text
//! envelope = 0x03 || eph_x25519_pk(32) || mlkem_ct(1568) || AES-256-GCM(padded body) || tag(16)
//! ss_x     = X25519(eph_sk, recipient_agree_pk)          (refused if non-contributory)
//! ss_kem, mlkem_ct = ML-KEM-1024.Encaps(recipient_kem_pk)
//! okm(44)  = HKDF-SHA-384(salt = "cruisemesh/hybrid-seal/v3",
//!                         ikm  = ss_kem || ss_x,
//!                         info = frame(mlkem_ct) || frame(eph_x25519_pk)
//!                             || frame(recipient_agree_pk) || frame(recipient_kem_pk))
//! key      = okm[0..32], nonce = okm[32..44]
//! aad      = the envelope header: 0x03 || eph_x25519_pk || mlkem_ct
//! ```
//!
//! The KDF input carries both shared secrets, the KEM ciphertext and every
//! public key in play, the same shape as the X-Wing and TLS hybrid combiners:
//! no key or ciphertext substitution yields the same message key. Each
//! envelope draws a fresh ephemeral X25519 key and a fresh encapsulation, so
//! the derived key is used exactly once and a derived nonce is safe. The
//! signed body inside is the version-2 body, bound to the recipient's X25519
//! key ([`SignatureBinding::Pairwise`]); a version-3 envelope is never opened
//! under the legacy rule. The signature itself is still Ed25519.
//!
//! Version 3 is sealed only to a contact who has announced an ML-KEM key
//! ([`crate::KIND_KEM_KEY`]); everyone else still gets [`SEAL_ENVELOPE_VERSION`].
//! A build that predates version 3 never receives one, because it never
//! announces a key. Once a contact's key is known, the store seals version 3
//! to them unconditionally and has no fallback (see
//! `MessageStore::seal_to_contact`).

use std::borrow::Cow;

use aes_gcm::aead::Payload;
use aes_gcm::{Aes256Gcm, KeyInit as _};
use crypto_box::aead::{Aead, AeadCore};
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use ml_kem::kem::{Decapsulate, Encapsulate, KeyExport};
use ml_kem::{MlKem1024, Seed};
use rand_core::{OsRng, RngCore};
use sha2::Sha384;

use crate::identity::derive_user_id;
use crate::{CoreError, Identity};

/// Legacy pairwise envelope: the signature covers the bare payload and binds
/// no recipient. Opened only through [`SignatureBinding::Legacy`].
///
/// REMOVAL: the legacy open path (this version on open, and
/// [`SignatureBinding::Legacy`]) can be deleted once (a) every supported
/// build seals version 2 ([`SEAL_ENVELOPE_VERSION`] flipped and shipped), (b)
/// longer than [`crate::DEFAULT_EXPIRY_MS`] has passed since the last
/// version-1 sealing build went out of support, so no live envelope still
/// carries it, and (c) nothing re-opens stored version-1 ciphertext (the §8
/// sync-record backlog re-sealed on inbox-key rotation in `revocation.rs`).
/// Tracked in issue #497.
const ENVELOPE_VERSION_LEGACY: u8 = 1;
/// Current pairwise envelope: the signature covers a domain-separated
/// transcript binding the recipient's X25519 public key.
const ENVELOPE_VERSION_BOUND: u8 = 2;
/// Whether this build seals bound (version-2) signatures, pairwise and group
/// alike. Held at `false` for one release so builds that predate version 2
/// keep receiving mail; see the module docs ("Rollout"). Setting it to `true`
/// is the whole second step (issue #497): [`SEAL_ENVELOPE_VERSION`] and
/// `groups::SEAL_GROUP_ENVELOPE_VERSION` both derive from it, so the pairwise
/// and group seals cannot be flipped apart.
pub(crate) const SEAL_BOUND_SIGNATURE: bool = false;
/// The pairwise envelope version this build seals; see
/// [`SEAL_BOUND_SIGNATURE`].
const SEAL_ENVELOPE_VERSION: u8 = if SEAL_BOUND_SIGNATURE {
    ENVELOPE_VERSION_BOUND
} else {
    ENVELOPE_VERSION_LEGACY
};
/// Hybrid post-quantum pairwise envelope: X25519 + ML-KEM-1024 key
/// establishment, AES-256-GCM, version-2 (bound) signature inside. See the
/// module docs ("Version 3").
pub(crate) const ENVELOPE_VERSION_HYBRID: u8 = 3;
/// Length of an ML-KEM-1024 encapsulation (public) key, FIPS 203 table 3.
pub const KEM_PUBLIC_KEY_LEN: usize = 1568;
/// Length of an ML-KEM-1024 ciphertext, FIPS 203 table 3.
pub const KEM_CIPHERTEXT_LEN: usize = 1568;
/// Length of the stored ML-KEM decapsulation-key seed `d || z` (FIPS 203
/// §7.1); the seed is the preferred private-key serialization.
pub const KEM_SEED_LEN: usize = 64;
const HYBRID_HEADER_LEN: usize = 1 + EPHEMERAL_PK_LEN + KEM_CIPHERTEXT_LEN;
const HYBRID_TAG_LEN: usize = 16;
const HYBRID_KEY_LEN: usize = 32;
const HYBRID_NONCE_LEN: usize = 12;
/// HKDF salt for the version-3 combiner: a fixed domain label, so these keys
/// can never coincide with keys derived for anything else.
const HYBRID_KDF_SALT: &[u8] = b"cruisemesh/hybrid-seal/v3";
const EPHEMERAL_PK_LEN: usize = 32;
const NONCE_LEN: usize = 24;
pub(crate) const PAD_BUCKET: usize = 256;
pub(crate) const SIGN_PK_LEN: usize = 32;
pub(crate) const SIGNATURE_LEN: usize = 64;

/// Signature domain for a version-2 pairwise body.
const PAIRWISE_SIGNATURE_DOMAIN: &[u8] = b"cruisemesh/sealed-body/pairwise/v2";
/// Signature domain for a version-2 group body ([`crate::groups`]).
const GROUP_SIGNATURE_DOMAIN: &[u8] = b"cruisemesh/sealed-body/group/v2";

/// What a signature is bound to, beyond the payload itself.
///
/// The wire body is the same for every variant (`sender_sign_pk ||
/// signature || payload`); only the bytes the signature covers differ. The
/// opener chooses the variant from the envelope version and supplies the
/// binding from its *own* state (its own public key, the group it opened
/// with), never from anything the sender wrote.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SignatureBinding<'a> {
    /// Version 1 (pairwise and group): the bare payload. Opening only, in
    /// practice; see [`ENVELOPE_VERSION_LEGACY`] for when it can be removed.
    Legacy,
    /// Version 2 pairwise: bound to the recipient's X25519 public key.
    Pairwise { recipient_agree_pk: &'a [u8] },
    /// Version 2 group: bound to the group id.
    Group { group_id: &'a [u8] },
}

impl SignatureBinding<'_> {
    /// The exact bytes the Ed25519 signature covers.
    ///
    /// Version 2 transcript: `frame(domain) || frame(binding) ||
    /// sender_sign_pk(32) || frame(payload)`, where `frame(x)` is a u32
    /// big-endian length followed by `x`. Every variable field is framed, so
    /// no two distinct `(domain, binding, payload)` triples share a
    /// transcript.
    fn transcript<'p>(
        &self,
        sender_sign_pk: &[u8],
        payload: &'p [u8],
    ) -> Result<Cow<'p, [u8]>, CoreError> {
        let (domain, binding) = match *self {
            SignatureBinding::Legacy => return Ok(Cow::Borrowed(payload)),
            SignatureBinding::Pairwise { recipient_agree_pk } => {
                (PAIRWISE_SIGNATURE_DOMAIN, recipient_agree_pk)
            }
            SignatureBinding::Group { group_id } => (GROUP_SIGNATURE_DOMAIN, group_id),
        };
        let mut out = Vec::with_capacity(
            12 + domain.len() + binding.len() + sender_sign_pk.len() + payload.len(),
        );
        write_framed(&mut out, domain)?;
        write_framed(&mut out, binding)?;
        out.extend_from_slice(sender_sign_pk);
        write_framed(&mut out, payload)?;
        Ok(Cow::Owned(out))
    }
}

fn write_framed(out: &mut Vec<u8>, field: &[u8]) -> Result<(), CoreError> {
    let len = u32::try_from(field.len())
        .map_err(|_| CoreError::Crypto("signed field too long".to_string()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field);
    Ok(())
}

/// True when `payload` begins exactly like a version-2 transcript. A legacy
/// open refuses such a payload: otherwise Bob could take a version-2 body,
/// rebuild its transcript (every input is public to him), and present the
/// transcript as the "payload" of a version-1 body, which would verify.
fn looks_like_bound_transcript(payload: &[u8]) -> bool {
    [PAIRWISE_SIGNATURE_DOMAIN, GROUP_SIGNATURE_DOMAIN]
        .iter()
        .any(|domain| {
            payload.len() >= 4
                && payload[..4] == (domain.len() as u32).to_be_bytes()
                && payload[4..].starts_with(domain)
        })
}

/// A payload recovered from a sealed envelope, with the sender identified
/// and their signature already verified.
#[derive(uniffi::Record, Clone, Debug, PartialEq)]
pub struct OpenedMessage {
    pub sender_user_id: Vec<u8>,
    pub payload: Vec<u8>,
}

/// Sign `payload` with `sender`'s Ed25519 key, pad it, and seal it to
/// `recipient_agree_pk` (an X25519 public key, e.g. from a `FriendCard`).
#[uniffi::export]
pub fn seal_message(
    sender: Identity,
    recipient_agree_pk: Vec<u8>,
    payload: Vec<u8>,
) -> Result<Vec<u8>, CoreError> {
    seal_message_as_version(
        &sender,
        &recipient_agree_pk,
        &payload,
        SEAL_ENVELOPE_VERSION,
    )
}

/// [`seal_message`] at an explicit envelope version. Private so the rollout
/// step stays one constant; tests use it to exercise both versions.
fn seal_message_as_version(
    sender: &Identity,
    recipient_agree_pk: &[u8],
    payload: &[u8],
    version: u8,
) -> Result<Vec<u8>, CoreError> {
    let recipient_pk = public_key_from_bytes(recipient_agree_pk)?;
    let binding = match version {
        ENVELOPE_VERSION_LEGACY => SignatureBinding::Legacy,
        ENVELOPE_VERSION_BOUND => SignatureBinding::Pairwise {
            recipient_agree_pk: recipient_pk.as_bytes(),
        },
        other => {
            return Err(CoreError::Crypto(format!(
                "cannot seal envelope version {other}"
            )))
        }
    };
    let padded = sign_and_pad(sender, binding, payload)?;

    let ephemeral_sk = SecretKey::generate(&mut OsRng);
    let ephemeral_pk = ephemeral_sk.public_key();
    let sealing_box = SalsaBox::new(&recipient_pk, &ephemeral_sk);
    let nonce = SalsaBox::generate_nonce(&mut OsRng);
    let ciphertext = sealing_box
        .encrypt(&nonce, padded.as_slice())
        .map_err(|_| CoreError::Crypto("seal failed".to_string()))?;

    let mut envelope = Vec::with_capacity(1 + EPHEMERAL_PK_LEN + NONCE_LEN + ciphertext.len());
    envelope.push(version);
    envelope.extend_from_slice(ephemeral_pk.as_bytes());
    envelope.extend_from_slice(nonce.as_slice());
    envelope.extend_from_slice(&ciphertext);
    Ok(envelope)
}

/// Sign `payload`, pad it, and seal it as a version-3 hybrid envelope to a
/// recipient holding both `recipient_agree_pk` (X25519) and
/// `recipient_kem_pk` (ML-KEM-1024). See the module docs ("Version 3").
///
/// Never falls back to a classical envelope: a malformed KEM key is an error.
pub(crate) fn seal_message_hybrid(
    sender: &Identity,
    recipient_agree_pk: &[u8],
    recipient_kem_pk: &[u8],
    payload: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let recipient_pk = public_key_from_bytes(recipient_agree_pk)?;
    let kem_ek = kem_encapsulation_key_from_bytes(recipient_kem_pk)?;
    let padded = sign_and_pad(
        sender,
        SignatureBinding::Pairwise {
            recipient_agree_pk: recipient_pk.as_bytes(),
        },
        payload,
    )?;

    let ephemeral_sk = x25519_dalek::StaticSecret::random_from_rng(OsRng);
    let ephemeral_pk = x25519_dalek::PublicKey::from(&ephemeral_sk);
    let ss_x =
        ephemeral_sk.diffie_hellman(&x25519_dalek::PublicKey::from(*recipient_pk.as_bytes()));
    if !ss_x.was_contributory() {
        return Err(CoreError::Crypto("non-contributory X25519 key".to_string()));
    }
    let (kem_ct, ss_kem) = kem_ek.encapsulate();

    let mut envelope = Vec::with_capacity(HYBRID_HEADER_LEN + padded.len() + HYBRID_TAG_LEN);
    envelope.push(ENVELOPE_VERSION_HYBRID);
    envelope.extend_from_slice(ephemeral_pk.as_bytes());
    envelope.extend_from_slice(kem_ct.as_slice());
    let (key, nonce) = hybrid_message_key(
        ss_kem.as_slice(),
        ss_x.as_bytes(),
        kem_ct.as_slice(),
        ephemeral_pk.as_bytes(),
        recipient_pk.as_bytes(),
        recipient_kem_pk,
    )?;
    let cipher = Aes256Gcm::new_from_slice(&key).expect("fixed AES-256 key size");
    let ciphertext = cipher
        .encrypt(
            aes_gcm::Nonce::from_slice(&nonce),
            Payload {
                msg: &padded,
                aad: &envelope,
            },
        )
        .map_err(|_| CoreError::Crypto("seal failed".to_string()))?;
    envelope.extend_from_slice(&ciphertext);
    Ok(envelope)
}

/// The version-3 combiner: HKDF-SHA-384 over both shared secrets, keyed to
/// the KEM ciphertext and every public key involved. Returns the AES-256 key
/// and the GCM nonce.
fn hybrid_message_key(
    ss_kem: &[u8],
    ss_x: &[u8],
    kem_ct: &[u8],
    ephemeral_pk: &[u8],
    recipient_agree_pk: &[u8],
    recipient_kem_pk: &[u8],
) -> Result<([u8; HYBRID_KEY_LEN], [u8; HYBRID_NONCE_LEN]), CoreError> {
    let mut ikm = Vec::with_capacity(ss_kem.len() + ss_x.len());
    ikm.extend_from_slice(ss_kem);
    ikm.extend_from_slice(ss_x);
    let mut info = Vec::with_capacity(16 + kem_ct.len() + 64 + recipient_kem_pk.len());
    write_framed(&mut info, kem_ct)?;
    write_framed(&mut info, ephemeral_pk)?;
    write_framed(&mut info, recipient_agree_pk)?;
    write_framed(&mut info, recipient_kem_pk)?;
    let mut okm = [0u8; HYBRID_KEY_LEN + HYBRID_NONCE_LEN];
    Hkdf::<Sha384>::new(Some(HYBRID_KDF_SALT), &ikm)
        .expand(&info, &mut okm)
        .map_err(|_| CoreError::Crypto("hybrid key derivation failed".to_string()))?;
    ikm.fill(0);
    let mut key = [0u8; HYBRID_KEY_LEN];
    let mut nonce = [0u8; HYBRID_NONCE_LEN];
    key.copy_from_slice(&okm[..HYBRID_KEY_LEN]);
    nonce.copy_from_slice(&okm[HYBRID_KEY_LEN..]);
    okm.fill(0);
    Ok((key, nonce))
}

/// Open a version-3 envelope with the recipient's X25519 secret and ML-KEM
/// seed.
fn open_hybrid(
    agree_sk: &[u8],
    kem_seed: &[u8],
    sealed: &[u8],
) -> Result<OpenedMessage, CoreError> {
    if sealed.len() < HYBRID_HEADER_LEN + HYBRID_TAG_LEN {
        return Err(CoreError::Crypto("envelope too short".to_string()));
    }
    let (header, ciphertext) = sealed.split_at(HYBRID_HEADER_LEN);
    let ephemeral_pk_bytes = &header[1..1 + EPHEMERAL_PK_LEN];
    let kem_ct_bytes = &header[1 + EPHEMERAL_PK_LEN..];

    let recipient_sk = secret_key_from_bytes(agree_sk)?;
    let own_agree_pk = recipient_sk.public_key();
    let x_sk = x25519_dalek::StaticSecret::from(
        <[u8; 32]>::try_from(agree_sk).map_err(|_| key_len_err(32, agree_sk.len()))?,
    );
    let ephemeral_arr: [u8; 32] = ephemeral_pk_bytes
        .try_into()
        .map_err(|_| key_len_err(32, ephemeral_pk_bytes.len()))?;
    let ss_x = x_sk.diffie_hellman(&x25519_dalek::PublicKey::from(ephemeral_arr));
    if !ss_x.was_contributory() {
        return Err(CoreError::Crypto("open failed".to_string()));
    }

    let kem_dk = kem_decapsulation_key_from_seed(kem_seed)?;
    let own_kem_pk = kem_dk.encapsulation_key().to_bytes();
    let kem_ct = ml_kem::ml_kem_1024::Ciphertext::try_from(kem_ct_bytes)
        .map_err(|_| CoreError::Crypto("invalid ML-KEM ciphertext length".to_string()))?;
    // ML-KEM decapsulation never fails: a ciphertext for any other key yields
    // an unrelated (implicit-rejection) secret, and the AEAD below refuses it.
    let ss_kem = kem_dk.decapsulate(&kem_ct);

    let (key, nonce) = hybrid_message_key(
        ss_kem.as_slice(),
        ss_x.as_bytes(),
        kem_ct_bytes,
        ephemeral_pk_bytes,
        own_agree_pk.as_bytes(),
        own_kem_pk.as_slice(),
    )?;
    let cipher = Aes256Gcm::new_from_slice(&key).expect("fixed AES-256 key size");
    let padded = cipher
        .decrypt(
            aes_gcm::Nonce::from_slice(&nonce),
            Payload {
                msg: ciphertext,
                aad: header,
            },
        )
        .map_err(|_| CoreError::Crypto("open failed".to_string()))?;
    // As for version 2, the binding is this device's own X25519 key, never a
    // value read from the envelope.
    open_signed_payload(
        &padded,
        SignatureBinding::Pairwise {
            recipient_agree_pk: own_agree_pk.as_bytes(),
        },
    )
}

/// Open a sealed envelope with `recipient`'s keys, verify the embedded
/// signature, and return the sender's UserID alongside the plaintext payload.
///
/// Opens every pairwise version this build knows: 1 and 2 with the X25519
/// key, 3 (hybrid) with the X25519 key and the identity's ML-KEM seed.
#[uniffi::export]
pub fn open_message(recipient: Identity, sealed: Vec<u8>) -> Result<OpenedMessage, CoreError> {
    if sealed.first() == Some(&ENVELOPE_VERSION_HYBRID) {
        let Some(kem_seed) = recipient.kem_seed.as_deref() else {
            return Err(CoreError::Crypto(
                "hybrid envelope but this identity holds no ML-KEM key".to_string(),
            ));
        };
        return open_hybrid(&recipient.agree_sk, kem_seed, &sealed);
    }
    open_sealed_with_agree_sk(&recipient.agree_sk, &sealed)
}

/// The same open, addressed by a bare X25519 secret rather than by an
/// [`Identity`].
///
/// [`open_message`] is the whole-identity form every contact-facing path uses;
/// this one exists because `specs/multi-device-v1.md` §6 gives a *person* — not
/// a device identity — a scoped inbox key, and §8's sync records are sealed to
/// exactly that key ([`crate::core_open_sync_record`]). The envelope format,
/// the padding, and the embedded-signature check are identical; only the
/// question "which secret opens this" differs, so it stays one implementation
/// rather than two that could drift.
pub(crate) fn open_sealed_with_agree_sk(
    agree_sk: &[u8],
    sealed: &[u8],
) -> Result<OpenedMessage, CoreError> {
    if sealed.len() < 1 + EPHEMERAL_PK_LEN + NONCE_LEN {
        return Err(CoreError::Crypto("envelope too short".to_string()));
    }
    let (version, rest) = sealed.split_at(1);
    let version = version[0];
    if version == ENVELOPE_VERSION_HYBRID {
        // A bare X25519 secret (an inbox key) has no ML-KEM half, and nothing
        // seals a hybrid envelope to one.
        return Err(CoreError::Crypto(
            "hybrid envelope needs an identity with an ML-KEM key".to_string(),
        ));
    }
    if version != ENVELOPE_VERSION_LEGACY && version != ENVELOPE_VERSION_BOUND {
        return Err(CoreError::Crypto(format!(
            "unsupported envelope version {version} (this client opens {ENVELOPE_VERSION_LEGACY} and {ENVELOPE_VERSION_BOUND})"
        )));
    }
    let (ephemeral_pk_bytes, rest) = rest.split_at(EPHEMERAL_PK_LEN);
    let (nonce_bytes, ciphertext) = rest.split_at(NONCE_LEN);

    let ephemeral_pk = public_key_from_bytes(ephemeral_pk_bytes)?;
    let recipient_sk = secret_key_from_bytes(agree_sk)?;
    let opening_box = SalsaBox::new(&ephemeral_pk, &recipient_sk);
    // `nonce_bytes` is exactly NONCE_LEN bytes: it came from splitting at a
    // fixed offset after the length check above, so this can't panic.
    let nonce = *crypto_box::Nonce::from_slice(nonce_bytes);
    let padded = opening_box
        .decrypt(&nonce, ciphertext)
        .map_err(|_| CoreError::Crypto("open failed".to_string()))?;
    // The binding is this device's own public key, derived from the secret
    // that just opened the box -- never a value read from the envelope. A body
    // signed for anyone else's key fails here. A version-2 envelope is never
    // checked under the legacy rule, whatever its body looks like.
    let own_agree_pk = recipient_sk.public_key();
    let binding = if version == ENVELOPE_VERSION_BOUND {
        SignatureBinding::Pairwise {
            recipient_agree_pk: own_agree_pk.as_bytes(),
        }
    } else {
        SignatureBinding::Legacy
    };
    open_signed_payload(&padded, binding)
}

pub(crate) fn sign_and_pad(
    sender: &Identity,
    binding: SignatureBinding<'_>,
    payload: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let signing_key = signing_key_from_bytes(&sender.sign_sk)?;
    let signature = signing_key.sign(&binding.transcript(&sender.sign_pk, payload)?);

    let mut signed_body = Vec::with_capacity(SIGN_PK_LEN + SIGNATURE_LEN + payload.len());
    signed_body.extend_from_slice(&sender.sign_pk);
    signed_body.extend_from_slice(&signature.to_bytes());
    signed_body.extend_from_slice(payload);
    Ok(pad_to_bucket(&signed_body))
}

pub(crate) fn open_signed_payload(
    padded: &[u8],
    binding: SignatureBinding<'_>,
) -> Result<OpenedMessage, CoreError> {
    let signed_body = unpad(padded)?;
    if signed_body.len() < SIGN_PK_LEN + SIGNATURE_LEN {
        return Err(CoreError::Crypto("signed body too short".to_string()));
    }
    let (sender_sign_pk, rest) = signed_body.split_at(SIGN_PK_LEN);
    let (signature_bytes, message_payload) = rest.split_at(SIGNATURE_LEN);

    if matches!(binding, SignatureBinding::Legacy) && looks_like_bound_transcript(message_payload) {
        return Err(CoreError::SignatureInvalid);
    }

    let verifying_key = verifying_key_from_bytes(sender_sign_pk)?;
    let signature = Signature::from_bytes(
        signature_bytes
            .try_into()
            .map_err(|_| CoreError::Crypto("invalid signature length".to_string()))?,
    );
    verifying_key
        .verify(
            &binding.transcript(sender_sign_pk, message_payload)?,
            &signature,
        )
        .map_err(|_| CoreError::SignatureInvalid)?;

    Ok(OpenedMessage {
        sender_user_id: derive_user_id(sender_sign_pk).to_vec(),
        payload: message_payload.to_vec(),
    })
}

pub(crate) fn pad_to_bucket(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    let padded_len = out.len().div_ceil(PAD_BUCKET) * PAD_BUCKET;
    out.resize(padded_len.max(PAD_BUCKET), 0);
    out
}

pub(crate) fn unpad(data: &[u8]) -> Result<Vec<u8>, CoreError> {
    if data.len() < 4 {
        return Err(CoreError::Crypto("padded body too short".to_string()));
    }
    let corrupt = || CoreError::Crypto("corrupt padding length".to_string());
    // Checked end offset: on 32-bit targets `4 + len` wraps for a hostile
    // length near u32::MAX, so never trust the declared length unchecked.
    let len = usize::try_from(u32::from_le_bytes(data[0..4].try_into().unwrap()))
        .map_err(|_| corrupt())?;
    let end = len.checked_add(4).ok_or_else(corrupt)?;
    data.get(4..end).map(<[u8]>::to_vec).ok_or_else(corrupt)
}

pub(crate) fn signing_key_from_bytes(bytes: &[u8]) -> Result<SigningKey, CoreError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| key_len_err(32, bytes.len()))?;
    Ok(SigningKey::from_bytes(&arr))
}

pub(crate) fn verifying_key_from_bytes(bytes: &[u8]) -> Result<VerifyingKey, CoreError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| key_len_err(32, bytes.len()))?;
    VerifyingKey::from_bytes(&arr)
        .map_err(|_| CoreError::Crypto("invalid Ed25519 public key".to_string()))
}

fn public_key_from_bytes(bytes: &[u8]) -> Result<PublicKey, CoreError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| key_len_err(32, bytes.len()))?;
    Ok(PublicKey::from(arr))
}

fn secret_key_from_bytes(bytes: &[u8]) -> Result<SecretKey, CoreError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| key_len_err(32, bytes.len()))?;
    Ok(SecretKey::from(arr))
}

/// A fresh, uniformly random ML-KEM-1024 seed `d || z`.
pub(crate) fn generate_kem_seed() -> Vec<u8> {
    let mut seed = vec![0u8; KEM_SEED_LEN];
    OsRng.fill_bytes(&mut seed);
    seed
}

fn kem_decapsulation_key_from_seed(
    seed: &[u8],
) -> Result<ml_kem::ml_kem_1024::DecapsulationKey, CoreError> {
    let seed = Seed::try_from(seed).map_err(|_| key_len_err(KEM_SEED_LEN as u32, seed.len()))?;
    Ok(ml_kem::DecapsulationKey::<MlKem1024>::from_seed(seed))
}

/// The ML-KEM-1024 encapsulation key for a stored seed.
pub(crate) fn kem_public_key_from_seed(seed: &[u8]) -> Result<Vec<u8>, CoreError> {
    Ok(kem_decapsulation_key_from_seed(seed)?
        .encapsulation_key()
        .to_bytes()
        .to_vec())
}

/// Parse and validate (FIPS 203 §7.2 modulus check) an ML-KEM-1024
/// encapsulation key.
pub(crate) fn kem_encapsulation_key_from_bytes(
    bytes: &[u8],
) -> Result<ml_kem::ml_kem_1024::EncapsulationKey, CoreError> {
    let key = ml_kem::Key::<ml_kem::ml_kem_1024::EncapsulationKey>::try_from(bytes)
        .map_err(|_| key_len_err(KEM_PUBLIC_KEY_LEN as u32, bytes.len()))?;
    ml_kem::ml_kem_1024::EncapsulationKey::new(&key)
        .map_err(|_| CoreError::Crypto("invalid ML-KEM-1024 public key".to_string()))
}

pub(crate) fn key_len_err(expected: u32, actual: usize) -> CoreError {
    CoreError::InvalidKeyLength {
        expected,
        actual: actual as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::generate_identity;

    #[test]
    fn seal_then_open_round_trips_and_identifies_sender() {
        let alice = generate_identity();
        let bob = generate_identity();

        let sealed = seal_message(
            alice.clone(),
            bob.agree_pk.clone(),
            b"meet at the buffet at 6".to_vec(),
        )
        .expect("seal succeeds");
        let opened = open_message(bob, sealed).expect("open succeeds");

        assert_eq!(opened.payload, b"meet at the buffet at 6");
        assert_eq!(opened.sender_user_id, alice.user_id);
    }

    #[test]
    fn wrong_recipient_cannot_open() {
        let alice = generate_identity();
        let bob = generate_identity();
        let mallory = generate_identity();

        let sealed =
            seal_message(alice, bob.agree_pk.clone(), b"secret".to_vec()).expect("seal succeeds");
        let err = open_message(mallory, sealed).unwrap_err();
        assert!(matches!(err, CoreError::Crypto(_)));
    }

    #[test]
    fn tampered_ciphertext_fails_to_open() {
        let alice = generate_identity();
        let bob = generate_identity();

        let mut sealed = seal_message(alice, bob.agree_pk.clone(), b"meet at the buffet".to_vec())
            .expect("seal succeeds");
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;

        let err = open_message(bob, sealed).unwrap_err();
        assert!(matches!(err, CoreError::Crypto(_)));
    }

    #[test]
    fn short_message_is_padded_to_bucket_size() {
        let alice = generate_identity();
        let bob = generate_identity();

        let sealed =
            seal_message(alice, bob.agree_pk.clone(), b"hi".to_vec()).expect("seal succeeds");
        // envelope = version byte + 32-byte ephemeral pk + 24-byte nonce + (256-byte padded body + 16-byte AEAD tag)
        assert_eq!(sealed.len(), 1 + 32 + 24 + 256 + 16);
    }

    #[test]
    fn message_spanning_two_buckets_pads_to_second_bucket() {
        let alice = generate_identity();
        let bob = generate_identity();

        // signed body = 32 (sender pk) + 64 (sig) + payload; push just past one 256-byte bucket.
        let payload = vec![0u8; 200];
        let sealed = seal_message(alice, bob.agree_pk.clone(), payload).expect("seal succeeds");
        assert_eq!(sealed.len(), 1 + 32 + 24 + 512 + 16);
    }

    #[test]
    fn unknown_envelope_version_is_rejected() {
        let alice = generate_identity();
        let bob = generate_identity();

        let mut sealed =
            seal_message(alice, bob.agree_pk.clone(), b"hi".to_vec()).expect("seal succeeds");
        assert_eq!(sealed[0], SEAL_ENVELOPE_VERSION);
        sealed[0] = 0x7F; // a future version this client doesn't speak

        let err = open_message(bob, sealed).unwrap_err();
        assert!(matches!(err, CoreError::Crypto(_)));
    }

    /// Bob's half of the forwarding attack: open an envelope sealed to him,
    /// keep the decrypted (signed, padded) body byte-for-byte, and seal it
    /// again to `new_recipient_agree_pk` under `new_version`. Everything here
    /// is something any recipient can do with their own key.
    fn reseal_body(
        sealed: &[u8],
        opener_agree_sk: &[u8],
        new_recipient_agree_pk: &[u8],
        new_version: u8,
    ) -> Vec<u8> {
        let padded = decrypt_body(sealed, opener_agree_sk);
        seal_padded_body(&padded, new_recipient_agree_pk, new_version)
    }

    fn decrypt_body(sealed: &[u8], opener_agree_sk: &[u8]) -> Vec<u8> {
        let ephemeral_pk = public_key_from_bytes(&sealed[1..1 + EPHEMERAL_PK_LEN]).unwrap();
        let nonce_start = 1 + EPHEMERAL_PK_LEN;
        let nonce = *crypto_box::Nonce::from_slice(&sealed[nonce_start..nonce_start + NONCE_LEN]);
        let opener = secret_key_from_bytes(opener_agree_sk).unwrap();
        SalsaBox::new(&ephemeral_pk, &opener)
            .decrypt(&nonce, &sealed[nonce_start + NONCE_LEN..])
            .expect("the original recipient can decrypt")
    }

    fn seal_padded_body(padded: &[u8], recipient_agree_pk: &[u8], version: u8) -> Vec<u8> {
        let recipient_pk = public_key_from_bytes(recipient_agree_pk).unwrap();
        let ephemeral_sk = SecretKey::generate(&mut OsRng);
        let nonce = SalsaBox::generate_nonce(&mut OsRng);
        let ciphertext = SalsaBox::new(&recipient_pk, &ephemeral_sk)
            .encrypt(&nonce, padded)
            .unwrap();
        let mut out = vec![version];
        out.extend_from_slice(ephemeral_sk.public_key().as_bytes());
        out.extend_from_slice(nonce.as_slice());
        out.extend_from_slice(&ciphertext);
        out
    }

    #[test]
    fn default_seal_uses_the_rollout_version_and_round_trips() {
        let alice = generate_identity();
        let bob = generate_identity();

        let sealed = seal_message(alice.clone(), bob.agree_pk.clone(), b"hi".to_vec()).unwrap();
        assert_eq!(sealed[0], SEAL_ENVELOPE_VERSION);
        let opened = open_message(bob, sealed).unwrap();
        assert_eq!(opened.payload, b"hi");
        assert_eq!(opened.sender_user_id, alice.user_id);
    }

    #[test]
    fn bound_envelope_round_trips_and_identifies_sender() {
        let alice = generate_identity();
        let bob = generate_identity();

        let sealed = seal_message_as_version(
            &alice,
            &bob.agree_pk,
            b"meet at the buffet at 6",
            ENVELOPE_VERSION_BOUND,
        )
        .unwrap();
        assert_eq!(sealed[0], ENVELOPE_VERSION_BOUND);
        // Same size as the legacy envelope: the binding is signed, not sent.
        assert_eq!(sealed.len(), 1 + 32 + 24 + 256 + 16);
        let opened = open_message(bob, sealed).unwrap();
        assert_eq!(opened.payload, b"meet at the buffet at 6");
        assert_eq!(opened.sender_user_id, alice.user_id);
    }

    /// The finding this version exists for: Bob re-seals Alice's signed body to
    /// Carol, and Carol must not accept it as Alice's.
    #[test]
    fn bound_body_resealed_to_a_third_party_fails_signature() {
        let alice = generate_identity();
        let bob = generate_identity();
        let carol = generate_identity();

        let to_bob = seal_message_as_version(
            &alice,
            &bob.agree_pk,
            b"only for bob",
            ENVELOPE_VERSION_BOUND,
        )
        .unwrap();
        let forwarded = reseal_body(
            &to_bob,
            &bob.agree_sk,
            &carol.agree_pk,
            ENVELOPE_VERSION_BOUND,
        );

        let err = open_message(carol, forwarded).unwrap_err();
        assert!(matches!(err, CoreError::SignatureInvalid), "{err:?}");
    }

    /// Bob cannot dodge the binding by relabelling the forward as version 1.
    #[test]
    fn bound_body_downgraded_to_legacy_fails_signature() {
        let alice = generate_identity();
        let bob = generate_identity();
        let carol = generate_identity();

        let to_bob = seal_message_as_version(
            &alice,
            &bob.agree_pk,
            b"only for bob",
            ENVELOPE_VERSION_BOUND,
        )
        .unwrap();
        let forwarded = reseal_body(
            &to_bob,
            &bob.agree_sk,
            &carol.agree_pk,
            ENVELOPE_VERSION_LEGACY,
        );

        let err = open_message(carol, forwarded).unwrap_err();
        assert!(matches!(err, CoreError::SignatureInvalid), "{err:?}");
    }

    /// Nor by rebuilding the version-2 transcript (all public to him) and
    /// presenting it as a version-1 payload, which Alice's signature does
    /// cover byte-for-byte.
    #[test]
    fn bound_transcript_smuggled_as_a_legacy_payload_is_refused() {
        let alice = generate_identity();
        let bob = generate_identity();
        let carol = generate_identity();

        let to_bob = seal_message_as_version(
            &alice,
            &bob.agree_pk,
            b"only for bob",
            ENVELOPE_VERSION_BOUND,
        )
        .unwrap();
        let body = unpad(&decrypt_body(&to_bob, &bob.agree_sk)).unwrap();
        let (sign_pk, rest) = body.split_at(SIGN_PK_LEN);
        let (signature, payload) = rest.split_at(SIGNATURE_LEN);
        let transcript = SignatureBinding::Pairwise {
            recipient_agree_pk: &bob.agree_pk,
        }
        .transcript(sign_pk, payload)
        .unwrap();
        let mut smuggled = sign_pk.to_vec();
        smuggled.extend_from_slice(signature);
        smuggled.extend_from_slice(&transcript);
        let forwarded = seal_padded_body(
            &pad_to_bucket(&smuggled),
            &carol.agree_pk,
            ENVELOPE_VERSION_LEGACY,
        );

        let err = open_message(carol, forwarded).unwrap_err();
        assert!(matches!(err, CoreError::SignatureInvalid), "{err:?}");
    }

    /// A pairwise body is not a group body: with the same binding bytes,
    /// signer and payload, the two domains still produce different
    /// transcripts, and both are recognised by the legacy-path guard.
    #[test]
    fn pairwise_and_group_transcripts_never_coincide() {
        let sign_pk = [7u8; 32];
        let binding = [9u8; 32];
        let pairwise = SignatureBinding::Pairwise {
            recipient_agree_pk: &binding,
        }
        .transcript(&sign_pk, b"x")
        .unwrap();
        let group = SignatureBinding::Group { group_id: &binding }
            .transcript(&sign_pk, b"x")
            .unwrap();
        assert_ne!(pairwise, group);
        assert!(looks_like_bound_transcript(&pairwise));
        assert!(looks_like_bound_transcript(&group));
        assert!(!looks_like_bound_transcript(b"x"));
    }

    /// A version-1 envelope built exactly the way pre-version-2 builds built
    /// it -- signature over the bare payload, written out here independently
    /// of `sign_and_pad` -- still opens, because sender fleets upgrade at
    /// different times.
    #[test]
    fn envelope_from_a_pre_binding_build_still_opens() {
        let alice = generate_identity();
        let bob = generate_identity();
        let payload = b"sent from an older build";

        let signature = signing_key_from_bytes(&alice.sign_sk)
            .unwrap()
            .sign(payload);
        let mut body = alice.sign_pk.clone();
        body.extend_from_slice(&signature.to_bytes());
        body.extend_from_slice(payload);
        let sealed = seal_padded_body(&pad_to_bucket(&body), &bob.agree_pk, 1);

        let opened = open_message(bob, sealed).unwrap();
        assert_eq!(opened.payload, payload);
        assert_eq!(opened.sender_user_id, alice.user_id);
    }

    /// The residual exposure while the legacy open path exists, pinned so
    /// removing it is a visible decision: a version-1 body (what this build
    /// still seals during the rollout) can be forwarded. Delete this test with
    /// the legacy path.
    #[test]
    fn legacy_body_remains_forwardable_until_the_legacy_path_is_removed() {
        let alice = generate_identity();
        let bob = generate_identity();
        let carol = generate_identity();

        let to_bob = seal_message_as_version(
            &alice,
            &bob.agree_pk,
            b"only for bob",
            ENVELOPE_VERSION_LEGACY,
        )
        .unwrap();
        let forwarded = reseal_body(
            &to_bob,
            &bob.agree_sk,
            &carol.agree_pk,
            ENVELOPE_VERSION_LEGACY,
        );
        assert!(open_message(carol, forwarded).is_ok());
    }

    #[test]
    fn sealing_an_unknown_version_is_refused() {
        let alice = generate_identity();
        let bob = generate_identity();
        assert!(seal_message_as_version(&alice, &bob.agree_pk, b"x", 3).is_err());
    }

    // --- Version 3: hybrid X25519 + ML-KEM-1024 -----------------------------

    fn kem_pk(identity: &Identity) -> Vec<u8> {
        crate::core_identity_kem_public_key(identity.clone()).expect("identity has a KEM key")
    }

    /// An identity as a build that predates hybrid sealing holds it.
    fn classical(identity: &Identity) -> Identity {
        Identity {
            kem_seed: None,
            ..identity.clone()
        }
    }

    #[test]
    fn hybrid_seal_round_trips_and_identifies_sender() {
        let alice = generate_identity();
        let bob = generate_identity();

        let sealed = seal_message_hybrid(
            &alice,
            &bob.agree_pk,
            &kem_pk(&bob),
            b"meet at the buffet at 6",
        )
        .unwrap();
        assert_eq!(sealed[0], ENVELOPE_VERSION_HYBRID);
        // version + X25519 ephemeral + ML-KEM ciphertext + one padded bucket + tag
        assert_eq!(sealed.len(), 1 + 32 + KEM_CIPHERTEXT_LEN + 256 + 16);
        let opened = open_message(bob, sealed).unwrap();
        assert_eq!(opened.payload, b"meet at the buffet at 6");
        assert_eq!(opened.sender_user_id, alice.user_id);
    }

    #[test]
    fn hybrid_seal_is_randomized() {
        let alice = generate_identity();
        let bob = generate_identity();
        let one = seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"x").unwrap();
        let two = seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"x").unwrap();
        assert_ne!(one[1..HYBRID_HEADER_LEN], two[1..HYBRID_HEADER_LEN]);
        assert_ne!(one, two);
    }

    /// Interop, new receiver: an identity holding an ML-KEM key still opens
    /// every classical envelope an older sender can produce.
    #[test]
    fn hybrid_capable_identity_opens_classical_envelopes() {
        let old_sender = classical(&generate_identity());
        let bob = generate_identity();
        assert!(bob.kem_seed.is_some());
        for version in [ENVELOPE_VERSION_LEGACY, ENVELOPE_VERSION_BOUND] {
            let sealed =
                seal_message_as_version(&old_sender, &bob.agree_pk, b"from an old build", version)
                    .unwrap();
            let opened = open_message(bob.clone(), sealed).unwrap();
            assert_eq!(opened.payload, b"from an old build");
            assert_eq!(opened.sender_user_id, old_sender.user_id);
        }
    }

    /// Interop, old receiver: what this build seals to a contact without a
    /// KEM key is the classical rollout version, which an identity with no
    /// ML-KEM seed (an older build) opens; and a hybrid envelope that somehow
    /// reached such an identity fails closed instead of misparsing.
    #[test]
    fn classical_identity_opens_default_seal_and_refuses_hybrid() {
        let alice = generate_identity();
        let old_bob = classical(&generate_identity());

        let sealed = seal_message(alice.clone(), old_bob.agree_pk.clone(), b"hi".to_vec()).unwrap();
        assert_eq!(sealed[0], SEAL_ENVELOPE_VERSION);
        assert_eq!(
            open_message(old_bob.clone(), sealed).unwrap().payload,
            b"hi"
        );

        let bob_with_kem = core_identity_ensure_kem_for_test(&old_bob);
        let hybrid =
            seal_message_hybrid(&alice, &old_bob.agree_pk, &kem_pk(&bob_with_kem), b"hi").unwrap();
        assert!(matches!(
            open_message(old_bob, hybrid),
            Err(CoreError::Crypto(_))
        ));
    }

    fn core_identity_ensure_kem_for_test(identity: &Identity) -> Identity {
        crate::core_identity_ensure_kem(identity.clone())
    }

    #[test]
    fn hybrid_tampering_anywhere_fails_to_open() {
        let alice = generate_identity();
        let bob = generate_identity();
        let sealed =
            seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"meet at the buffet")
                .unwrap();
        // Ephemeral X25519 key, ML-KEM ciphertext (start and end), AEAD
        // ciphertext, and the tag.
        for index in [
            1,
            1 + EPHEMERAL_PK_LEN,
            HYBRID_HEADER_LEN - 1,
            HYBRID_HEADER_LEN,
            sealed.len() - 1,
        ] {
            let mut tampered = sealed.clone();
            tampered[index] ^= 0x01;
            let err = open_message(bob.clone(), tampered).unwrap_err();
            assert!(matches!(err, CoreError::Crypto(_)), "byte {index}: {err:?}");
        }
        assert!(open_message(bob.clone(), sealed[..sealed.len() - 1].to_vec()).is_err());
        assert!(open_message(bob, sealed[..HYBRID_HEADER_LEN].to_vec()).is_err());
    }

    /// Breaking either half alone is not enough: the right X25519 key with
    /// the wrong ML-KEM key, and the reverse, both fail.
    #[test]
    fn hybrid_needs_both_secrets() {
        let alice = generate_identity();
        let bob = generate_identity();
        let mallory = generate_identity();
        let sealed = seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"x").unwrap();

        let right_x_wrong_kem = Identity {
            kem_seed: mallory.kem_seed.clone(),
            ..bob.clone()
        };
        assert!(open_message(right_x_wrong_kem, sealed.clone()).is_err());
        let wrong_x_right_kem = Identity {
            kem_seed: bob.kem_seed.clone(),
            ..mallory
        };
        assert!(open_message(wrong_x_right_kem, sealed).is_err());
    }

    /// The hybrid body is the bound (version-2) body: Bob cannot forward
    /// Alice's message to Carol under any envelope version.
    #[test]
    fn hybrid_body_resealed_to_a_third_party_fails_signature() {
        let alice = generate_identity();
        let bob = generate_identity();
        let carol = generate_identity();
        let to_bob =
            seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"only for bob").unwrap();

        // Bob decrypts it with his own keys...
        let header = &to_bob[..HYBRID_HEADER_LEN];
        let x_sk =
            x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(&bob.agree_sk[..]).unwrap());
        let eph: [u8; 32] = header[1..33].try_into().unwrap();
        let ss_x = x_sk.diffie_hellman(&x25519_dalek::PublicKey::from(eph));
        let dk = kem_decapsulation_key_from_seed(bob.kem_seed.as_deref().unwrap()).unwrap();
        let ct = ml_kem::ml_kem_1024::Ciphertext::try_from(&header[33..]).unwrap();
        let ss_kem = dk.decapsulate(&ct);
        let (key, nonce) = hybrid_message_key(
            ss_kem.as_slice(),
            ss_x.as_bytes(),
            &header[33..],
            &eph,
            &bob.agree_pk,
            &kem_pk(&bob),
        )
        .unwrap();
        let padded = Aes256Gcm::new_from_slice(&key)
            .unwrap()
            .decrypt(
                aes_gcm::Nonce::from_slice(&nonce),
                Payload {
                    msg: &to_bob[HYBRID_HEADER_LEN..],
                    aad: header,
                },
            )
            .unwrap();

        // ...and re-seals the body to Carol, bound or legacy.
        for version in [ENVELOPE_VERSION_BOUND, ENVELOPE_VERSION_LEGACY] {
            let forwarded = seal_padded_body(&padded, &carol.agree_pk, version);
            let err = open_message(carol.clone(), forwarded).unwrap_err();
            assert!(matches!(err, CoreError::SignatureInvalid), "{err:?}");
        }
    }

    #[test]
    fn hybrid_seal_refuses_a_malformed_kem_key_rather_than_falling_back() {
        let alice = generate_identity();
        let bob = generate_identity();
        let mut bad = kem_pk(&bob);
        assert!(seal_message_hybrid(&alice, &bob.agree_pk, &bad[..100], b"x").is_err());
        // Coefficients >= q fail FIPS 203's encapsulation-key check.
        bad[..2].copy_from_slice(&[0xFF, 0xFF]);
        assert!(seal_message_hybrid(&alice, &bob.agree_pk, &bad, b"x").is_err());
    }

    #[test]
    fn inbox_key_open_path_refuses_a_hybrid_envelope() {
        let alice = generate_identity();
        let bob = generate_identity();
        let sealed = seal_message_hybrid(&alice, &bob.agree_pk, &kem_pk(&bob), b"x").unwrap();
        assert!(matches!(
            open_sealed_with_agree_sk(&bob.agree_sk, &sealed),
            Err(CoreError::Crypto(_))
        ));
    }

    #[test]
    fn ensure_kem_mints_once_and_keeps_an_existing_seed() {
        let old = classical(&generate_identity());
        let upgraded = crate::core_identity_ensure_kem(old.clone());
        let seed = upgraded.kem_seed.clone().expect("minted");
        assert_eq!(seed.len(), KEM_SEED_LEN);
        assert_eq!(upgraded.agree_sk, old.agree_sk);
        assert_eq!(
            crate::core_identity_ensure_kem(upgraded.clone()).kem_seed,
            Some(seed)
        );
        assert_eq!(kem_pk(&upgraded).len(), KEM_PUBLIC_KEY_LEN);
        assert_eq!(crate::core_identity_kem_public_key(old), None);
    }

    /// A declared length near `u32::MAX` must be rejected, not wrap. On a
    /// 32-bit target (armeabi-v7a) `4 + len` overflowed `usize` for
    /// `len >= u32::MAX - 3`, the bounds check passed and the slice panicked.
    #[test]
    fn unpad_rejects_lengths_that_overflow_usize_on_32_bit() {
        for len in [u32::MAX, u32::MAX - 1, u32::MAX - 2, u32::MAX - 3] {
            let mut padded = len.to_le_bytes().to_vec();
            padded.extend_from_slice(&[0u8; 252]);
            let err = unpad(&padded).unwrap_err();
            assert!(matches!(err, CoreError::Crypto(_)), "len {len:#x}");
        }
    }

    #[test]
    fn unpad_rejects_length_one_past_the_buffer() {
        let mut padded = 253u32.to_le_bytes().to_vec();
        padded.extend_from_slice(&[0u8; 252]);
        assert!(matches!(unpad(&padded), Err(CoreError::Crypto(_))));

        padded[0..4].copy_from_slice(&252u32.to_le_bytes());
        assert_eq!(unpad(&padded).expect("exact fit").len(), 252);
    }
}
