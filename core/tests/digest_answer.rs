//! Answering a peer's digest, between two real stores: nothing they confirmed
//! is resent at every meeting, and nothing they lack is lost to age.

use cruisemesh_core::{
    core_inbound_gate, encode_attachment_payload, generate_identity, open_message,
    AttachmentMediaType, AuthoredEnvelope, Contact, CoreAttachmentPayload, CoreInboundGate, Group,
    Identity, MessageStore, OutboundEnvelope, DEFAULT_EXPIRY_MS, KIND_ATTACHMENT_MANIFEST,
    KIND_FRIEND_REQUEST, KIND_PROFILE_SYNC, KIND_RECEIPT, KIND_TEXT, RECEIPT_TYPE_DELIVERED,
};

const NOW: i64 = 1_700_000_000_000;
const HOUR: i64 = 60 * 60 * 1_000;
const DAY: i64 = 24 * HOUR;

fn contact(identity: &Identity) -> Contact {
    Contact {
        user_id: identity.user_id.clone(),
        name: "Friend".into(),
        sign_pk: identity.sign_pk.clone(),
        agree_pk: identity.agree_pk.clone(),
        relay_url: None,
        relay_token: None,
        nickname: None,
    }
}

struct Phone {
    me: Identity,
    store: MessageStore,
}

impl Phone {
    fn new() -> Self {
        Phone {
            me: generate_identity(),
            store: MessageStore::open(":memory:".into()).unwrap(),
        }
    }

    fn id(&self) -> Vec<u8> {
        self.me.user_id.clone()
    }

    fn write(
        &self,
        to: &Phone,
        kind: u8,
        payload: &[u8],
        reply: Option<Vec<u8>>,
    ) -> AuthoredEnvelope {
        self.store
            .author_pairwise_message(
                self.me.clone(),
                contact(&to.me),
                kind,
                payload.to_vec(),
                reply,
                NOW,
            )
            .unwrap()
    }

    /// An envelope that opens: visible messages leave a row, and control
    /// messages here only a position, as a kind the build does not know does.
    fn receive(&self, from: &Phone, envelope: &OutboundEnvelope, now: i64) {
        assert_eq!(
            core_inbound_gate(true, envelope.hop_ttl, envelope.expiry, now),
            CoreInboundGate::Dispatch,
            "lamport {} was dropped on arrival",
            envelope.lamport
        );
        open_message(self.me.clone(), envelope.sealed.clone()).unwrap();
        if envelope.kind == KIND_TEXT || envelope.kind == KIND_ATTACHMENT_MANIFEST {
            let stored = from
                .store
                .messages_after(self.id(), from.id(), envelope.lamport - 1)
                .unwrap()
                .remove(0);
            self.store
                .insert_incoming_message(
                    cruisemesh_core::StoredMessage {
                        chat_id: from.id(),
                        ..stored
                    },
                    envelope.msg_id.clone(),
                    None,
                )
                .unwrap();
        } else {
            self.store
                .record_consumed_hidden_lamport(
                    from.id(),
                    from.id(),
                    envelope.lamport,
                    envelope.kind,
                )
                .unwrap();
        }
    }

    fn confirmed_by(&self, peer: &Phone, through: u64) {
        self.store
            .record_receipt(
                peer.id(),
                self.id(),
                RECEIPT_TYPE_DELIVERED,
                through,
                None,
                None,
            )
            .unwrap();
    }

    fn reports_about(&self, peer: &Phone) -> u64 {
        self.store
            .chat_digest(peer.id())
            .unwrap()
            .into_iter()
            .find(|entry| entry.sender_user_id == peer.id())
            .map_or(0, |entry| entry.through_lamport)
    }

    fn answer(&self, to: &Phone, now: i64) -> Vec<OutboundEnvelope> {
        self.store.prune_expired_outbound_envelopes(now).unwrap();
        self.store
            .digest_answer(
                self.me.clone(),
                contact(&to.me),
                to.reports_about(self),
                now,
            )
            .unwrap()
    }
}

fn friends() -> (Phone, Phone) {
    let (a, b) = (Phone::new(), Phone::new());
    a.store.upsert_contact(contact(&b.me)).unwrap();
    b.store.upsert_contact(contact(&a.me)).unwrap();
    (a, b)
}

fn photo() -> Vec<u8> {
    encode_attachment_payload(CoreAttachmentPayload {
        media_type: AttachmentMediaType::Image,
        mime_type: "image/jpeg".into(),
        duration_ms: 0,
        blob: vec![7; 150_000],
        caption: String::new(),
    })
    .unwrap()
}

fn lamports(envelopes: &[OutboundEnvelope]) -> Vec<u64> {
    envelopes.iter().map(|envelope| envelope.lamport).collect()
}

#[test]
fn a_chat_delivered_in_full_is_never_resent() {
    let (a, b) = friends();
    let mut last = 0;
    for round in 0..4 {
        for (kind, payload) in [
            (KIND_PROFILE_SYNC, vec![round; 400]),
            (KIND_TEXT, b"deck nine".to_vec()),
            (KIND_ATTACHMENT_MANIFEST, photo()),
        ] {
            let sent = a.write(&b, kind, &payload, None);
            b.receive(&a, &sent.envelope, NOW);
            last = sent.envelope.lamport;
        }
    }
    a.confirmed_by(&b, last);
    assert_eq!(b.reports_about(&a), last);
    assert!(a.answer(&b, NOW + HOUR).is_empty());
    assert!(a.answer(&b, NOW + 8 * DAY).is_empty());
}

#[test]
fn an_undelivered_message_still_arrives_after_its_delivery_lifetime() {
    let (a, b) = friends();
    let first = a.write(&b, KIND_TEXT, b"one", None);
    a.write(&b, KIND_TEXT, b"two", Some(first.envelope.msg_id.clone()));

    let later = NOW + 9 * DAY;
    let answer = a.answer(&b, later);
    assert_eq!(lamports(&answer), vec![1, 2]);
    assert_eq!(answer[0].msg_id, first.envelope.msg_id);
    for envelope in &answer {
        b.receive(&a, envelope, later);
    }
    assert_eq!(b.reports_about(&a), 2);

    let reply = open_message(b.me.clone(), answer[1].sealed.clone()).unwrap();
    assert_eq!(
        cruisemesh_core::decode_extended_message_body(reply.payload)
            .unwrap()
            .reply_to_msg_id,
        Some(first.envelope.msg_id),
        "a repaired reply still quotes what it answers"
    );
}

/// The peer's receipt says "through 3" though 1 never landed. It leads the
/// answer; the rest is not offered again while the peer reports the same gap.
#[test]
fn a_confirmed_gap_is_repaired_without_resending_the_chat_at_every_meeting() {
    let (a, b) = friends();
    let sent: Vec<_> = (0..3)
        .map(|_| a.write(&b, KIND_TEXT, b"hi", None).envelope)
        .collect();
    b.receive(&a, &sent[1], NOW);
    b.receive(&a, &sent[2], NOW);
    a.confirmed_by(&b, 3);

    assert_eq!(lamports(&a.answer(&b, NOW + 1)), vec![1, 2, 3]);
    assert!(a.answer(&b, NOW + 60_000).is_empty());
    let unconfirmed = a.write(&b, KIND_TEXT, b"new", None).envelope.lamport;
    assert_eq!(lamports(&a.answer(&b, NOW + 120_000)), vec![unconfirmed]);

    let again = a.answer(&b, NOW + 2 * HOUR);
    assert_eq!(again[0].lamport, 1);
    b.receive(&a, &again[0], NOW + 2 * HOUR);
    assert_eq!(b.reports_about(&a), 3);
}

#[test]
fn confirmed_photos_are_offered_a_megabyte_at_a_time() {
    let (a, b) = friends();
    for _ in 0..20 {
        a.write(&b, KIND_ATTACHMENT_MANIFEST, &photo(), None);
    }
    a.confirmed_by(&b, 20);
    let bytes: usize = a.answer(&b, NOW + 1).iter().map(|e| e.sealed.len()).sum();
    assert!((1_000_000..1_300_000).contains(&bytes), "{bytes}");
}

/// A receipt has no place in the stream: it is consumed at position 0, and must
/// not make the phone report that it holds nothing.
#[test]
fn a_consumed_receipt_does_not_hide_what_the_phone_holds() {
    let (a, b) = friends();
    let sent = a.write(&b, KIND_TEXT, b"hi", None).envelope;
    b.receive(&a, &sent, NOW);
    assert!(b
        .store
        .record_consumed_hidden_lamport(a.id(), a.id(), 0, KIND_RECEIPT)
        .unwrap());
    assert_eq!(b.reports_about(&a), 1);
}

/// Three messages expire while two phones are apart. When they meet, something
/// newer lands first, and its receipt covers the three as well.
#[test]
fn an_expired_message_a_later_receipt_covered_is_still_delivered() {
    let (a, b) = friends();
    let first = a.write(&b, KIND_TEXT, b"before", None).envelope;
    b.receive(&a, &first, NOW);
    a.confirmed_by(&b, 1);
    for text in [b"one", b"two", b"six"] {
        a.write(&b, KIND_TEXT, text, None);
    }

    let later = NOW + 9 * DAY;
    let newer = a
        .store
        .author_pairwise_message(
            a.me.clone(),
            contact(&b.me),
            KIND_TEXT,
            b"back".to_vec(),
            None,
            later,
        )
        .unwrap()
        .envelope;
    b.receive(&a, &newer, later);
    a.confirmed_by(&b, newer.lamport);

    let answer = a.answer(&b, later);
    assert_eq!(lamports(&answer), vec![2, 3, 4, 5]);
    for envelope in &answer[..3] {
        b.receive(&a, envelope, later);
    }
    assert_eq!(b.reports_about(&a), newer.lamport);
    assert!(a.answer(&b, later + 1).is_empty());
}

/// A friend who reached the end of the chat and then reports an earlier
/// position was reset. That is not a gap, however far they have grown back.
#[test]
fn a_peer_that_went_backwards_is_not_sent_old_confirmed_messages() {
    let (a, b) = friends();
    for _ in 0..5 {
        a.write(&b, KIND_TEXT, b"old", None);
    }
    a.confirmed_by(&b, 5);
    let later = NOW + 30 * DAY;
    for reported in [5, 0, 2] {
        let answer = a
            .store
            .digest_answer(a.me.clone(), contact(&b.me), reported, later)
            .unwrap();
        assert!(answer.is_empty(), "reported {reported}");
    }
}

/// A friend who restored a backup without conversations, or was removed and
/// added again, reports an empty chat. Last month's messages stay where they
/// are, and nobody is asked to be friends a second time.
#[test]
fn an_empty_chat_does_not_bring_back_old_confirmed_messages() {
    let (a, b) = friends();
    a.write(&b, KIND_FRIEND_REQUEST, b"card", None);
    a.write(&b, KIND_PROFILE_SYNC, b"name", None);
    a.write(&b, KIND_TEXT, b"old", None);
    a.confirmed_by(&b, 3);
    let kinds: Vec<u8> = a
        .answer(&b, NOW + 30 * DAY)
        .iter()
        .map(|envelope| envelope.kind)
        .collect();
    assert_eq!(kinds, vec![KIND_PROFILE_SYNC]);
}

#[test]
fn an_undelivered_message_knows_when_it_gives_up() {
    let (a, b) = friends();
    let sent = a.write(&b, KIND_TEXT, b"hi", None);
    let expiry = |lamport| {
        a.store
            .outbound_message_expiry(b.id(), a.id(), lamport)
            .unwrap()
    };
    assert_eq!(expiry(sent.message.lamport), Some(NOW + DEFAULT_EXPIRY_MS));

    // Handing it over again starts the clock again.
    let later = NOW + 9 * DAY;
    a.answer(&b, later);
    assert_eq!(
        expiry(sent.message.lamport),
        Some(later + DEFAULT_EXPIRY_MS)
    );
}

#[test]
fn a_group_message_a_member_confirmed_is_not_resent_at_every_meeting() {
    let (a, b) = friends();
    let c = Phone::new();
    a.store.upsert_contact(contact(&c.me)).unwrap();
    let group: Group =
        cruisemesh_core::create_group("Family".into(), vec![a.id(), b.id(), c.id()]).unwrap();
    a.store.upsert_group(group.clone()).unwrap();
    a.store
        .queue_group_invites(
            a.me.clone(),
            group.clone(),
            vec![contact(&b.me), contact(&c.me)],
            NOW,
        )
        .unwrap();
    let text = a
        .store
        .author_group_message(
            a.me.clone(),
            group.clone(),
            KIND_TEXT,
            b"dinner".to_vec(),
            None,
            NOW,
        )
        .unwrap();
    let answer = |member: &Phone, now| {
        a.store
            .group_digest_answer(group.id.clone(), a.id(), member.id(), 0, now)
            .unwrap()
    };
    let to_b = answer(&b, NOW + 1);
    assert_eq!(to_b.len(), 2, "their own invite and the message");
    assert!(to_b.iter().all(|e| e.recipient_user_id != c.id()));

    a.store
        .record_group_receipt(
            group.id.clone(),
            a.id(),
            b.id(),
            RECEIPT_TYPE_DELIVERED,
            text.envelope.lamport,
            None,
        )
        .unwrap();
    assert_eq!(answer(&b, NOW + 2).len(), 2, "one repair offer");
    assert!(answer(&b, NOW + 3).is_empty());
    assert_eq!(answer(&c, NOW + 3).len(), 2, "others are unaffected");
    assert_eq!(
        a.store
            .outbound_message_expiry(group.id.clone(), a.id(), text.envelope.lamport)
            .unwrap(),
        None,
        "one expiry cannot speak for every member"
    );
}
