//! Hybrid post-quantum sealing for 1:1 mail: who holds an ML-KEM key, how a
//! contact learns ours, and the one place a pairwise seal picks its version.
//!
//! ## How a contact learns the key
//!
//! An ML-KEM-1024 public key is 1568 bytes. A friend card travels as a QR code
//! and a shareable link, and that much key material would roughly triple the
//! code, so the key is deliberately *not* on the card. It travels in-band
//! instead, as [`crate::KIND_KEM_KEY`]: a hidden 1:1 message sealed pairwise to
//! each contact and signed by the sender's Ed25519 identity key like every
//! other body, so a relay or a mule can neither forge nor alter it.
//!
//! The send side is one idempotent pass, [`MessageStore::announce_own_kem_key`],
//! modelled on DL-3's roster gossip: a per-contact ledger records which key a
//! contact was told and the lamport that carried it, and a contact is told
//! again only when the key changes, or when the announcement is neither
//! receipt-proven nor still deliverable. Shells call it at start, after adding
//! a contact and on each relay pass.
//!
//! A build that predates this kind drops it at its unhandled-kind arm (the
//! sealed-body tolerance every kind since 6 relies on) and so never learns a
//! key and never receives a hybrid envelope. [`crate::CAP_HYBRID_SEAL`] bounds
//! the spray of this hidden kind toward such a peer, exactly as the per-kind
//! bits do for kinds 9 and 21.
//!
//! An old peer's cumulative DELIVERED watermark eventually passes the
//! announcement anyway (the next text it stores moves it), which marks the
//! announcement proven even though that build ignored it. So the announcement
//! carries a "send me yours" flag: a device that does not yet hold the
//! recipient's key sets it, and the recipient answers by forgetting its ledger
//! row for that sender, so its next pass announces back. An upgraded peer
//! always starts out without our key, so its first announcement asks for ours.
//! The flag is computed from stored state at authoring time, so the exchange
//! settles after one round trip instead of echoing.
//!
//! ## Never downgrade
//!
//! Once a contact's key is stored, [`seal_to_contact`] seals every pairwise
//! envelope to them as version 3 and has no fallback: a stored key that fails
//! to parse is an error, never a quiet version-1 envelope. Nothing clears the
//! stored key short of deleting the contact. Re-importing their friend card
//! (which never carries the key) leaves it alone, and a replacement is
//! accepted only from a newer signed announcement.
//!
//! ## Scope
//!
//! This covers the pairwise seal in `authoring.rs`: chat messages, receipts,
//! invites and every hidden pairwise kind. Group envelopes, sync records
//! sealed to the person inbox key, LAN sessions, backups and signatures are
//! still classical; see the PR that introduced this module for the list.

use blake2::digest::{Update, VariableOutput};
use blake2::Blake2bVar;
use rusqlite::{params, Connection, OptionalExtension};

use crate::crypto::{
    kem_encapsulation_key_from_bytes, kem_public_key_from_seed, seal_message_hybrid,
    KEM_PUBLIC_KEY_LEN,
};
use crate::outbound_retirement::authored_delivery_lifetime_ms;
use crate::store::store_err;
use crate::{seal_message, AuthoredEnvelope, CoreError, Identity, MessageStore, KIND_KEM_KEY};

/// Wire version of the [`KIND_KEM_KEY`] content.
const KEM_KEY_CONTENT_VERSION: u8 = 1;
/// Flag: the sender does not hold the recipient's ML-KEM key, so the
/// recipient should announce theirs back.
const KEM_KEY_FLAG_WANTS_YOURS: u8 = 1;
/// Content length: `version(1) || flags(1) || kem_pk(1568)`.
const KEM_KEY_CONTENT_LEN: usize = 2 + KEM_PUBLIC_KEY_LEN;
/// How far ahead of this device's clock an announcement's epoch may sit. A
/// key stamped further in the future would otherwise pin that contact's key
/// against every honest replacement for as long as the stamp is ahead.
const KEM_KEY_MAX_FUTURE_SKEW_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) const KEM_KEY_SCHEMA_SQL: &str = "
-- Which of our ML-KEM keys each contact was last told about (by hash), when,
-- and the lamport of the envelope that carried it. Mirrors
-- roster_gossip_announcements; holds no secret.
CREATE TABLE IF NOT EXISTS kem_key_announcements (
    person_user_id    BLOB PRIMARY KEY,
    kem_pk_hash       BLOB NOT NULL,
    announced_at_ms   INTEGER NOT NULL,
    announced_lamport INTEGER NOT NULL DEFAULT 0
);
";

/// The decoded content of a [`KIND_KEM_KEY`] body.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct KemKeyContent {
    /// The sender's ML-KEM-1024 public key (1568 bytes).
    pub kem_pk: Vec<u8>,
    /// True when the sender does not yet hold the recipient's key and asks
    /// for it in return.
    pub wants_yours: bool,
}

/// Encode a [`KIND_KEM_KEY`] body: `0x01 || flags || kem_pk(1568)`.
#[uniffi::export]
pub fn encode_kem_key_content(content: KemKeyContent) -> Result<Vec<u8>, CoreError> {
    kem_encapsulation_key_from_bytes(&content.kem_pk)?;
    let mut out = Vec::with_capacity(KEM_KEY_CONTENT_LEN);
    out.push(KEM_KEY_CONTENT_VERSION);
    out.push(if content.wants_yours {
        KEM_KEY_FLAG_WANTS_YOURS
    } else {
        0
    });
    out.extend_from_slice(&content.kem_pk);
    Ok(out)
}

/// Decode and validate a [`KIND_KEM_KEY`] body. Unknown flag bits are
/// ignored so a later build can add some; a different version or length, or
/// a key that fails FIPS 203's encapsulation-key check, is malformed.
#[uniffi::export]
pub fn decode_kem_key_content(bytes: Vec<u8>) -> Result<KemKeyContent, CoreError> {
    if bytes.len() != KEM_KEY_CONTENT_LEN {
        return Err(CoreError::Malformed(format!(
            "ML-KEM key notice must be {KEM_KEY_CONTENT_LEN} bytes, got {}",
            bytes.len()
        )));
    }
    if bytes[0] != KEM_KEY_CONTENT_VERSION {
        return Err(CoreError::Malformed(format!(
            "unsupported ML-KEM key notice version {}",
            bytes[0]
        )));
    }
    let kem_pk = bytes[2..].to_vec();
    kem_encapsulation_key_from_bytes(&kem_pk)
        .map_err(|_| CoreError::Malformed("invalid ML-KEM-1024 public key".to_string()))?;
    Ok(KemKeyContent {
        kem_pk,
        wants_yours: bytes[1] & KEM_KEY_FLAG_WANTS_YOURS != 0,
    })
}

/// What one [`MessageStore::announce_own_kem_key`] pass did.
#[derive(uniffi::Record, Clone, Debug, PartialEq)]
pub struct KemKeyAnnouncement {
    /// One authored, sealed, durably queued envelope per contact newly told.
    /// The recipient is `message.chat_id`. Already queued, so a failed send
    /// costs a delay, not a delivery.
    pub envelopes: Vec<AuthoredEnvelope>,
    /// Contacts that already hold this key and were left alone.
    pub already_current: u32,
    /// Blocked contacts, which are told nothing.
    pub skipped_blocked: u32,
    /// Contacts this pass could not author for; left unrecorded so the next
    /// pass retries them.
    pub failed: u32,
}

/// Seal `body` to a contact, choosing the envelope version from what the
/// store knows: version 3 (hybrid) when the contact has announced an ML-KEM
/// key, the classical rollout version otherwise.
///
/// This is the downgrade guard. The decision reads the contact's stored key,
/// not anything the caller passes, so no shell can ask for a classical seal
/// to a contact who has a key, and a stored key that no longer parses is an
/// error rather than a fallback.
pub(crate) fn seal_to_contact(
    conn: &Connection,
    identity: Identity,
    contact_user_id: &[u8],
    agree_pk: Vec<u8>,
    body: Vec<u8>,
) -> Result<Vec<u8>, CoreError> {
    match stored_kem_pk(conn, contact_user_id)? {
        Some(kem_pk) => seal_message_hybrid(&identity, &agree_pk, &kem_pk, &body),
        None => seal_message(identity, agree_pk, body),
    }
}

fn stored_kem_pk(conn: &Connection, user_id: &[u8]) -> Result<Option<Vec<u8>>, CoreError> {
    conn.query_row(
        "SELECT kem_pk FROM contacts WHERE user_id = ?1",
        params![user_id],
        |row| row.get::<_, Option<Vec<u8>>>(0),
    )
    .optional()
    .map_err(store_err)
    .map(Option::flatten)
}

fn kem_pk_hash(kem_pk: &[u8]) -> Vec<u8> {
    let mut hasher = Blake2bVar::new(32).expect("valid blake2b output length");
    hasher.update(kem_pk);
    let mut out = vec![0u8; 32];
    hasher
        .finalize_variable(&mut out)
        .expect("output buffer matches configured length");
    out
}

struct AnnouncedEntry {
    kem_pk_hash: Vec<u8>,
    announced_at_ms: i64,
    announced_lamport: i64,
}

fn announced_entry(conn: &Connection, person: &[u8]) -> Result<Option<AnnouncedEntry>, CoreError> {
    conn.query_row(
        "SELECT kem_pk_hash, announced_at_ms, announced_lamport
         FROM kem_key_announcements WHERE person_user_id = ?1",
        params![person],
        |row| {
            Ok(AnnouncedEntry {
                kem_pk_hash: row.get(0)?,
                announced_at_ms: row.get(1)?,
                announced_lamport: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(store_err)
}

fn delivered_through(
    conn: &Connection,
    person: &[u8],
    own_user_id: &[u8],
) -> Result<i64, CoreError> {
    conn.query_row(
        "SELECT through_lamport FROM receipts
         WHERE chat_id = ?1 AND sender_user_id = ?2 AND receipt_type = ?3",
        params![person, own_user_id, crate::RECEIPT_TYPE_DELIVERED as i64],
        |row| row.get(0),
    )
    .optional()
    .map_err(store_err)
    .map(|through| through.unwrap_or(0))
}

/// Whether a recorded announcement still relieves us of telling this contact:
/// same key, and either receipt-proven or still inside the envelope's life.
fn announcement_covers(
    told: Option<&AnnouncedEntry>,
    hash: &[u8],
    now_ms: i64,
    delivered_through: i64,
) -> bool {
    let Some(entry) = told else { return false };
    if entry.kem_pk_hash.as_slice() != hash {
        return false;
    }
    if entry.announced_lamport > 0 && delivered_through >= entry.announced_lamport {
        return true;
    }
    now_ms
        < entry
            .announced_at_ms
            .saturating_add(authored_delivery_lifetime_ms(KIND_KEM_KEY))
}

/// Forget what a contact was told, so the next pass tells them again.
pub(crate) fn forget_person(conn: &Connection, person: &[u8]) -> Result<(), CoreError> {
    conn.execute(
        "DELETE FROM kem_key_announcements WHERE person_user_id = ?1",
        params![person],
    )
    .map_err(store_err)?;
    Ok(())
}

/// Drop ledger rows for people who are not contacts.
pub(crate) fn sweep_orphaned_persons(conn: &Connection) -> Result<(), CoreError> {
    conn.execute(
        "DELETE FROM kem_key_announcements
         WHERE person_user_id NOT IN (SELECT user_id FROM contacts)",
        [],
    )
    .map_err(store_err)?;
    Ok(())
}

#[uniffi::export]
impl MessageStore {
    /// The ML-KEM-1024 public key a contact has announced, or `None` while
    /// they have not (an older build, or a key notice still in flight). While
    /// it is `Some`, every pairwise envelope to them is hybrid.
    pub fn contact_kem_public_key(&self, user_id: Vec<u8>) -> Result<Option<Vec<u8>>, CoreError> {
        let conn = self.locked_conn();
        stored_kem_pk(&conn, &user_id)
    }

    /// Apply a contact's [`KIND_KEM_KEY`] notice. `epoch_ms` is the signed
    /// body's timestamp. Returns whether the stored key changed.
    ///
    /// Scoped to the sealing sender: the caller passes the verified sender of
    /// the envelope, and only that contact's row is touched. A notice older
    /// than (or as old as) the one already applied is ignored, so a replayed
    /// copy cannot roll a contact back to a retired key; one stamped more than
    /// a day ahead of `now_ms` is refused. Either way the "send me yours" flag
    /// is honoured, because answering it costs one envelope and refusing it
    /// could strand a peer on classical sealing.
    pub fn apply_contact_kem_key(
        &self,
        sender_user_id: Vec<u8>,
        content: KemKeyContent,
        epoch_ms: i64,
        now_ms: i64,
    ) -> Result<bool, CoreError> {
        kem_encapsulation_key_from_bytes(&content.kem_pk)?;
        let conn = self.locked_conn();
        let current: Option<(Option<Vec<u8>>, i64)> = conn
            .query_row(
                "SELECT kem_pk, kem_epoch FROM contacts WHERE user_id = ?1",
                params![sender_user_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(store_err)?;
        let Some((stored_pk, stored_epoch)) = current else {
            return Err(CoreError::Malformed(
                "ML-KEM key notice from someone who is not a contact".to_string(),
            ));
        };
        if content.wants_yours {
            forget_person(&conn, &sender_user_id)?;
        }
        if epoch_ms > now_ms.saturating_add(KEM_KEY_MAX_FUTURE_SKEW_MS) {
            return Ok(false);
        }
        if stored_pk.is_some() && epoch_ms <= stored_epoch {
            return Ok(false);
        }
        let changed = stored_pk.as_deref() != Some(content.kem_pk.as_slice());
        conn.execute(
            "UPDATE contacts SET kem_pk = ?2, kem_epoch = ?3 WHERE user_id = ?1",
            params![sender_user_id, content.kem_pk, epoch_ms],
        )
        .map_err(store_err)?;
        Ok(changed)
    }

    /// Tell every contact who is owed it this identity's ML-KEM public key.
    /// Idempotent; see the module docs. Returns an empty pass for an identity
    /// with no ML-KEM seed (a throwaway per-device identity, or a shell that
    /// has not upgraded its stored identity yet).
    pub fn announce_own_kem_key(
        &self,
        identity: Identity,
        now_ms: i64,
    ) -> Result<KemKeyAnnouncement, CoreError> {
        let mut announcement = KemKeyAnnouncement {
            envelopes: Vec::new(),
            already_current: 0,
            skipped_blocked: 0,
            failed: 0,
        };
        let Some(seed) = identity.kem_seed.as_deref() else {
            return Ok(announcement);
        };
        let kem_pk = kem_public_key_from_seed(seed)?;
        let hash = kem_pk_hash(&kem_pk);
        self.guard_link_gate(crate::device_link::activation::CoreLinkGatedAction::Author)?;
        for contact in self.list_contacts()? {
            if self.is_user_blocked(contact.user_id.clone())? {
                announcement.skipped_blocked += 1;
                continue;
            }
            let (told, delivered, holds_theirs) = {
                let conn = self.locked_conn();
                (
                    announced_entry(&conn, &contact.user_id)?,
                    delivered_through(&conn, &contact.user_id, &identity.user_id)?,
                    stored_kem_pk(&conn, &contact.user_id)?.is_some(),
                )
            };
            if announcement_covers(told.as_ref(), &hash, now_ms, delivered) {
                announcement.already_current += 1;
                continue;
            }
            let content = encode_kem_key_content(KemKeyContent {
                kem_pk: kem_pk.clone(),
                wants_yours: !holds_theirs,
            })?;
            let authored = match self.author_pairwise_message(
                identity.clone(),
                contact.clone(),
                KIND_KEM_KEY,
                content,
                None,
                now_ms,
            ) {
                Ok(authored) => authored,
                Err(_) => {
                    announcement.failed += 1;
                    continue;
                }
            };
            let recorded = {
                let conn = self.locked_conn();
                conn.execute(
                    "INSERT INTO kem_key_announcements
                         (person_user_id, kem_pk_hash, announced_at_ms, announced_lamport)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(person_user_id) DO UPDATE SET
                         kem_pk_hash = excluded.kem_pk_hash,
                         announced_at_ms = excluded.announced_at_ms,
                         announced_lamport = excluded.announced_lamport",
                    params![
                        contact.user_id,
                        hash,
                        now_ms,
                        authored.message.lamport as i64
                    ],
                )
            };
            if recorded.is_err() {
                announcement.failed += 1;
                continue;
            }
            announcement.envelopes.push(authored);
        }
        Ok(announcement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_extended_message_body, generate_identity, open_message, Contact};

    const NOW: i64 = 1_700_000_000_000;

    fn store() -> MessageStore {
        MessageStore::open(":memory:".to_string()).expect("in-memory store")
    }

    fn contact_of(identity: &Identity, name: &str) -> Contact {
        Contact {
            user_id: identity.user_id.clone(),
            name: name.to_string(),
            sign_pk: identity.sign_pk.clone(),
            agree_pk: identity.agree_pk.clone(),
            relay_url: None,
            relay_token: None,
            nickname: None,
        }
    }

    fn kem_pk(identity: &Identity) -> Vec<u8> {
        crate::core_identity_kem_public_key(identity.clone()).expect("has a KEM key")
    }

    fn author_text(store: &MessageStore, me: &Identity, to: &Identity) -> Vec<u8> {
        store
            .author_pairwise_message(
                me.clone(),
                contact_of(to, "peer"),
                crate::KIND_TEXT,
                b"hello".to_vec(),
                None,
                NOW,
            )
            .expect("authored")
            .envelope
            .sealed
    }

    /// Deliver every announcement envelope `from` authored to `to_store`, the
    /// way `deliver_inbound_body`'s arm does: open, decode, apply.
    fn deliver(
        announcement: &KemKeyAnnouncement,
        recipient: &Identity,
        recipient_store: &MessageStore,
        now_ms: i64,
    ) {
        for authored in &announcement.envelopes {
            if authored.message.chat_id != recipient.user_id {
                continue;
            }
            let opened = open_message(recipient.clone(), authored.envelope.sealed.clone())
                .expect("the addressed contact opens the notice");
            let body = decode_extended_message_body(opened.payload).expect("body");
            assert_eq!(body.kind, KIND_KEM_KEY);
            let content = decode_kem_key_content(body.content).expect("well-formed");
            recipient_store
                .apply_contact_kem_key(opened.sender_user_id, content, body.timestamp, now_ms)
                .expect("applies");
        }
    }

    #[test]
    fn content_round_trips_and_rejects_bad_keys() {
        let alice = generate_identity();
        let content = KemKeyContent {
            kem_pk: kem_pk(&alice),
            wants_yours: true,
        };
        let encoded = encode_kem_key_content(content.clone()).unwrap();
        assert_eq!(encoded.len(), KEM_KEY_CONTENT_LEN);
        assert_eq!(decode_kem_key_content(encoded.clone()).unwrap(), content);

        let mut wrong_version = encoded.clone();
        wrong_version[0] = 2;
        assert!(decode_kem_key_content(wrong_version).is_err());
        assert!(decode_kem_key_content(encoded[..encoded.len() - 1].to_vec()).is_err());
        let mut bad_key = encoded;
        bad_key[2] = 0xFF;
        bad_key[3] = 0xFF;
        assert!(decode_kem_key_content(bad_key).is_err());
    }

    /// Without a key on file the seal stays classical, so a contact on an
    /// older build keeps receiving mail it can open.
    #[test]
    fn contact_without_a_kem_key_gets_the_classical_envelope() {
        let store = store();
        let me = generate_identity();
        let bob = generate_identity();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        let sealed = author_text(&store, &me, &bob);
        assert_ne!(sealed[0], crate::crypto::ENVELOPE_VERSION_HYBRID);
        let old_bob = Identity {
            kem_seed: None,
            ..bob
        };
        assert_eq!(
            open_message(old_bob, sealed).unwrap().sender_user_id,
            me.user_id
        );
    }

    /// The whole exchange between two upgraded devices: each learns the other's
    /// key in one round trip, and every 1:1 envelope after it is hybrid.
    #[test]
    fn two_upgraded_contacts_exchange_keys_and_then_seal_hybrid() {
        let alice = generate_identity();
        let bob = generate_identity();
        let alice_store = store();
        let bob_store = store();
        alice_store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        bob_store
            .upsert_contact(contact_of(&alice, "Alice"))
            .unwrap();

        // Alice goes first and, holding nothing of Bob's, asks for his key.
        let from_alice = alice_store
            .announce_own_kem_key(alice.clone(), NOW)
            .unwrap();
        assert_eq!(from_alice.envelopes.len(), 1);
        deliver(&from_alice, &bob, &bob_store, NOW);
        assert_eq!(
            bob_store
                .contact_kem_public_key(alice.user_id.clone())
                .unwrap(),
            Some(kem_pk(&alice))
        );

        // Bob had already told Alice nothing; either way he now owes her his.
        let from_bob = bob_store
            .announce_own_kem_key(bob.clone(), NOW + 1)
            .unwrap();
        assert_eq!(from_bob.envelopes.len(), 1);
        // Bob's notice to Alice is itself hybrid: he now holds her key.
        assert_eq!(
            from_bob.envelopes[0].envelope.sealed[0],
            crate::crypto::ENVELOPE_VERSION_HYBRID
        );
        deliver(&from_bob, &alice, &alice_store, NOW + 1);
        assert_eq!(
            alice_store
                .contact_kem_public_key(bob.user_id.clone())
                .unwrap(),
            Some(kem_pk(&bob))
        );

        // Settled: Bob did not ask back (he held Alice's key), so nobody owes
        // anyone anything and the exchange does not echo.
        assert!(alice_store
            .announce_own_kem_key(alice.clone(), NOW + 2)
            .unwrap()
            .envelopes
            .is_empty());
        assert!(bob_store
            .announce_own_kem_key(bob.clone(), NOW + 2)
            .unwrap()
            .envelopes
            .is_empty());

        // Every pairwise kind is hybrid now, receipts included.
        let sealed = author_text(&alice_store, &alice, &bob);
        assert_eq!(sealed[0], crate::crypto::ENVELOPE_VERSION_HYBRID);
        assert!(!open_message(bob.clone(), sealed)
            .unwrap()
            .payload
            .is_empty());
        let receipt = alice_store
            .author_receipt(
                alice.clone(),
                contact_of(&bob, "Bob"),
                bob.user_id.clone(),
                crate::RECEIPT_TYPE_DELIVERED,
                1,
                NOW + 3,
            )
            .unwrap()
            .expect("a receipt is owed");
        assert_eq!(
            receipt.envelope.sealed[0],
            crate::crypto::ENVELOPE_VERSION_HYBRID
        );
    }

    /// The downgrade guard: once a contact has a key on file, nothing a shell
    /// can do short of deleting the contact gets a classical envelope to them.
    #[test]
    fn a_contact_with_a_kem_key_is_never_downgraded() {
        let store = store();
        let me = generate_identity();
        let bob = generate_identity();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        let content = KemKeyContent {
            kem_pk: kem_pk(&bob),
            wants_yours: false,
        };
        assert!(store
            .apply_contact_kem_key(bob.user_id.clone(), content, NOW, NOW)
            .unwrap());

        // Re-scanning his friend card (which never carries the key) through
        // either import path leaves the key in place.
        let mut renamed = contact_of(&bob, "Bobby");
        renamed.relay_url = Some("https://relay.example".to_string());
        renamed.relay_token = Some("token".to_string());
        store.upsert_contact(renamed.clone()).unwrap();
        store
            .upsert_imported_contact(contact_of(&bob, "Bob"))
            .unwrap();
        assert_eq!(
            store.contact_kem_public_key(bob.user_id.clone()).unwrap(),
            Some(kem_pk(&bob))
        );
        assert_eq!(
            author_text(&store, &me, &bob)[0],
            crate::crypto::ENVELOPE_VERSION_HYBRID
        );

        // A replayed older notice cannot roll the key back or clear it.
        let other = generate_identity();
        let stale = KemKeyContent {
            kem_pk: kem_pk(&other),
            wants_yours: false,
        };
        assert!(!store
            .apply_contact_kem_key(bob.user_id.clone(), stale, NOW - 1, NOW)
            .unwrap());
        assert_eq!(
            store.contact_kem_public_key(bob.user_id.clone()).unwrap(),
            Some(kem_pk(&bob))
        );

        // A stored key that stops parsing is an error, never a quiet fallback
        // to a classical envelope.
        {
            let conn = store.locked_conn();
            conn.execute(
                "UPDATE contacts SET kem_pk = X'00' WHERE user_id = ?1",
                params![bob.user_id],
            )
            .unwrap();
        }
        assert!(store
            .author_pairwise_message(
                me.clone(),
                contact_of(&bob, "Bob"),
                crate::KIND_TEXT,
                b"hello".to_vec(),
                None,
                NOW,
            )
            .is_err());
    }

    #[test]
    fn newer_notices_replace_and_future_ones_are_refused() {
        let store = store();
        let bob = generate_identity();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        let first = KemKeyContent {
            kem_pk: kem_pk(&bob),
            wants_yours: false,
        };
        let restored_bob = generate_identity();
        let second = KemKeyContent {
            kem_pk: kem_pk(&restored_bob),
            wants_yours: false,
        };

        // Too far ahead of our clock: refused.
        assert!(!store
            .apply_contact_kem_key(
                bob.user_id.clone(),
                first.clone(),
                NOW + KEM_KEY_MAX_FUTURE_SKEW_MS + 1,
                NOW,
            )
            .unwrap());
        assert_eq!(
            store.contact_kem_public_key(bob.user_id.clone()).unwrap(),
            None
        );

        assert!(store
            .apply_contact_kem_key(bob.user_id.clone(), first.clone(), NOW, NOW)
            .unwrap());
        // Same epoch again (a duplicate copy): no change.
        assert!(!store
            .apply_contact_kem_key(bob.user_id.clone(), second.clone(), NOW, NOW)
            .unwrap());
        // A newer signed notice with a new key wins.
        assert!(store
            .apply_contact_kem_key(bob.user_id.clone(), second, NOW + 10, NOW + 10)
            .unwrap());
        assert_eq!(
            store.contact_kem_public_key(bob.user_id.clone()).unwrap(),
            Some(kem_pk(&restored_bob))
        );

        // Only contacts: a stranger's notice is refused.
        let stranger = generate_identity();
        assert!(store
            .apply_contact_kem_key(stranger.user_id.clone(), first, NOW, NOW)
            .is_err());
    }

    /// The old-peer trap: a build that ignored our notice still acks past it
    /// once it stores the next text, so our ledger calls it proven. When that
    /// peer upgrades, its first notice asks for ours, and we answer.
    #[test]
    fn an_upgraded_peer_that_asks_is_told_again_even_after_proof() {
        let alice = generate_identity();
        let bob = generate_identity();
        let alice_store = store();
        alice_store.upsert_contact(contact_of(&bob, "Bob")).unwrap();

        let first = alice_store
            .announce_own_kem_key(alice.clone(), NOW)
            .unwrap();
        let lamport = first.envelopes[0].message.lamport;
        // Bob's old build acked past it without reading it.
        alice_store
            .record_receipt(
                bob.user_id.clone(),
                alice.user_id.clone(),
                crate::RECEIPT_TYPE_DELIVERED,
                lamport + 1,
                None,
                Some(NOW),
            )
            .unwrap();
        let far_later = NOW + 30 * 24 * 60 * 60 * 1000;
        assert!(alice_store
            .announce_own_kem_key(alice.clone(), far_later)
            .unwrap()
            .envelopes
            .is_empty());

        // Bob upgrades and announces, asking for Alice's key.
        let asks = KemKeyContent {
            kem_pk: kem_pk(&bob),
            wants_yours: true,
        };
        alice_store
            .apply_contact_kem_key(bob.user_id.clone(), asks, far_later, far_later)
            .unwrap();
        let answer = alice_store
            .announce_own_kem_key(alice.clone(), far_later + 1)
            .unwrap();
        assert_eq!(answer.envelopes.len(), 1);
        let opened = open_message(bob.clone(), answer.envelopes[0].envelope.sealed.clone())
            .expect("hybrid, to Bob's new key");
        let content = decode_kem_key_content(
            decode_extended_message_body(opened.payload)
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(content.kem_pk, kem_pk(&alice));
        assert!(!content.wants_yours, "Alice holds Bob's key now; no echo");
    }

    #[test]
    fn classical_identity_and_blocked_contacts_announce_nothing() {
        let store = store();
        let me = generate_identity();
        let bob = generate_identity();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        let classical = Identity {
            kem_seed: None,
            ..me.clone()
        };
        assert!(store
            .announce_own_kem_key(classical, NOW)
            .unwrap()
            .envelopes
            .is_empty());

        store.block_user(bob.user_id.clone(), NOW).unwrap();
        let pass = store.announce_own_kem_key(me, NOW).unwrap();
        assert!(pass.envelopes.is_empty());
        assert_eq!(pass.skipped_blocked, 1);
    }

    #[test]
    fn deleting_a_contact_forgets_their_key_and_what_they_were_told() {
        let store = store();
        let me = generate_identity();
        let bob = generate_identity();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        store
            .apply_contact_kem_key(
                bob.user_id.clone(),
                KemKeyContent {
                    kem_pk: kem_pk(&bob),
                    wants_yours: false,
                },
                NOW,
                NOW,
            )
            .unwrap();
        assert_eq!(
            store
                .announce_own_kem_key(me.clone(), NOW)
                .unwrap()
                .envelopes
                .len(),
            1
        );

        store.delete_contact(bob.user_id.clone(), NOW).unwrap();
        store.upsert_contact(contact_of(&bob, "Bob")).unwrap();
        assert_eq!(
            store.contact_kem_public_key(bob.user_id.clone()).unwrap(),
            None
        );
        assert_eq!(
            store
                .announce_own_kem_key(me, NOW + 1)
                .unwrap()
                .envelopes
                .len(),
            1
        );
    }
}
