//! What to send a peer whose digest says it is missing messages of ours.
//!
//! A digest names the last message the peer holds *without a gap*, so one
//! message they never got makes them ask for everything after it. Both shells
//! used to answer with exactly that, and rebuilt a message older than its
//! delivery lifetime with an expiry already past. The peer dropped it on
//! arrival, so the gap stayed, the message was lost, and the rest of the chat,
//! photos included, was sent again at every meeting. Three rules replace that:
//!
//! * What the peer has *not* confirmed is always sent, whatever its age. A
//!   delivery lifetime limits how long strangers' phones carry a message, not
//!   how long the author may hand it over in person.
//! * What the peer has already confirmed is offered again only once per
//!   [`CONFIRMED_REOFFER_INTERVAL_MS`] for the same reported position, and at
//!   most [`CONFIRMED_REOFFER_MAX_BYTES`] at a time, oldest first. A receipt
//!   covers everything below the newest message received, so "confirmed" can
//!   include one that was lost. That one sits right behind the position they
//!   report, so it leads the answer, and filling it moves the position.
//! * Confirmed messages past their delivery lifetime are offered only to a peer
//!   at the furthest position they ever reported, which is a gap. One reporting
//!   less has restored a backup without conversations, removed the friend, or
//!   linked a new phone, and is not asking for last month's chat.

use std::collections::HashMap;
use std::sync::PoisonError;

use rusqlite::params;

use crate::outbound_retirement::supersedes_queued_generations;
use crate::store::store_err;
use crate::{
    core_kind_persists_msg_id_row, default_expiry, Contact, CoreError, Identity, MessageStore,
    OutboundEnvelope, KIND_GROUP_INVITE, RECEIPT_TYPE_DELIVERED,
};

/// How long before the same confirmed messages are offered again to a peer
/// that keeps reporting the same position.
pub const CONFIRMED_REOFFER_INTERVAL_MS: i64 = 60 * 60 * 1_000;

/// Sealed bytes of confirmed messages one answer may carry.
pub const CONFIRMED_REOFFER_MAX_BYTES: usize = 1024 * 1024;

/// When each `(chat, peer, reported position)` was last offered confirmed
/// messages. In memory only: a restart costs one more offer.
#[derive(Default)]
pub(crate) struct ConfirmedOffers(HashMap<(Vec<u8>, Vec<u8>, u64), i64>);

impl ConfirmedOffers {
    fn is_recent(at_ms: i64, now_ms: i64) -> bool {
        // A clock set backwards must not hold a repair for longer than one
        // interval, so a stamp from the future does not count.
        (0..CONFIRMED_REOFFER_INTERVAL_MS).contains(&now_ms.saturating_sub(at_ms))
    }

    fn due(&self, key: &(Vec<u8>, Vec<u8>, u64), now_ms: i64) -> bool {
        !self
            .0
            .get(key)
            .is_some_and(|at_ms| Self::is_recent(*at_ms, now_ms))
    }

    fn note(&mut self, key: (Vec<u8>, Vec<u8>, u64), now_ms: i64) {
        self.0.retain(|_, at_ms| Self::is_recent(*at_ms, now_ms));
        self.0.insert(key, now_ms);
    }
}

/// The confirmed half of one answer.
struct ConfirmedLane {
    due: bool,
    bytes: usize,
}

impl ConfirmedLane {
    fn is_open(&self) -> bool {
        self.due && self.bytes < CONFIRMED_REOFFER_MAX_BYTES
    }
}

#[uniffi::export]
impl MessageStore {
    /// Our messages to `contact` that they are missing, given that their digest
    /// reports holding everything through `peer_has_through`. Oldest first.
    pub fn digest_answer(
        &self,
        identity: Identity,
        contact: Contact,
        peer_has_through: u64,
        now_ms: i64,
    ) -> Result<Vec<OutboundEnvelope>, CoreError> {
        let chat_id = contact.user_id.clone();
        let own_user_id = identity.user_id.clone();
        let confirmed_through =
            self.receipt_through(chat_id.clone(), own_user_id.clone(), RECEIPT_TYPE_DELIVERED)?;
        let mut queued: HashMap<u64, OutboundEnvelope> = self
            .outbound_envelopes_after(chat_id.clone(), own_user_id.clone(), peer_has_through)?
            .into_iter()
            .filter(|envelope| envelope.expiry > now_ms)
            .map(|envelope| (envelope.lamport, envelope))
            .collect();
        let key = (chat_id.clone(), chat_id.clone(), peer_has_through);
        let mut lane = self.confirmed_lane(&key, now_ms);
        let has_gap = self.note_peer_position(&chat_id, peer_has_through, confirmed_through)?;
        let mut answer = Vec::new();
        for message in self.messages_after(chat_id, own_user_id, peer_has_through)? {
            let confirmed = message.lamport <= confirmed_through;
            if !has_gap
                && default_expiry(message.timestamp) <= now_ms
                && !worth_reviving(message.kind, confirmed)
            {
                continue;
            }
            if confirmed && !lane.is_open() {
                continue;
            }
            let envelope = match queued.remove(&message.lamport) {
                Some(envelope) => envelope,
                None => {
                    self.backfill_pairwise_envelope(
                        identity.clone(),
                        contact.clone(),
                        message,
                        None,
                        now_ms,
                    )?
                    .envelope
                }
            };
            if confirmed {
                lane.bytes += envelope.sealed.len();
            }
            answer.push(envelope);
        }
        self.note_confirmed_lane(key, &lane, now_ms);
        Ok(answer)
    }

    /// The same for one group: our queued group messages, and invites addressed
    /// to this member, above the position they report.
    pub fn group_digest_answer(
        &self,
        group_id: Vec<u8>,
        own_user_id: Vec<u8>,
        peer_user_id: Vec<u8>,
        peer_has_through: u64,
        now_ms: i64,
    ) -> Result<Vec<OutboundEnvelope>, CoreError> {
        let confirmed_through = self.group_receipt_through(
            group_id.clone(),
            own_user_id.clone(),
            peer_user_id.clone(),
            RECEIPT_TYPE_DELIVERED,
        )?;
        let key = (group_id.clone(), peer_user_id.clone(), peer_has_through);
        let mut lane = self.confirmed_lane(&key, now_ms);
        let mut answer = Vec::new();
        for envelope in self.outbound_envelopes_after(group_id, own_user_id, peer_has_through)? {
            if envelope.expiry <= now_ms
                || (envelope.kind == KIND_GROUP_INVITE
                    && envelope.recipient_user_id != peer_user_id)
            {
                continue;
            }
            if envelope.lamport <= confirmed_through {
                if !lane.is_open() {
                    continue;
                }
                lane.bytes += envelope.sealed.len();
            }
            answer.push(envelope);
        }
        self.note_confirmed_lane(key, &lane, now_ms);
        Ok(answer)
    }
}

/// Whether a message past its delivery lifetime is still worth handing to a
/// peer that is not known to have a gap.
///
/// A snapshot always is: an old one changes nothing the peer can see, and it
/// closes the gap it left. Something a person wrote is, until the peer has
/// confirmed it. A friend request is not, because asking again weeks later is
/// a new request, and that is for the person to make.
fn worth_reviving(kind: u8, confirmed: bool) -> bool {
    supersedes_queued_generations(kind) || (core_kind_persists_msg_id_row(kind) && !confirmed)
}

impl MessageStore {
    /// Remember how far the peer says they have got, and say whether what
    /// follows is a gap: they are at the furthest position they ever reported.
    ///
    /// An empty chat is never one. A peer who has confirmed messages and holds
    /// none was reset, possibly before this device kept a record, so what they
    /// confirmed counts as reached and stays past as their position grows back.
    fn note_peer_position(
        &self,
        peer_user_id: &[u8],
        through: u64,
        confirmed_through: u64,
    ) -> Result<bool, CoreError> {
        let reached = if through == 0 {
            confirmed_through
        } else {
            through
        };
        let conn = self.locked_conn();
        conn.execute(
            "INSERT INTO peer_held_positions (peer_user_id, through_lamport)
             VALUES (?1, ?2)
             ON CONFLICT(peer_user_id) DO UPDATE SET through_lamport = excluded.through_lamport
             WHERE excluded.through_lamport > through_lamport",
            params![peer_user_id, reached as i64],
        )
        .map_err(store_err)?;
        let furthest: i64 = conn
            .query_row(
                "SELECT through_lamport FROM peer_held_positions WHERE peer_user_id = ?1",
                params![peer_user_id],
                |row| row.get(0),
            )
            .map_err(store_err)?;
        Ok(through > 0 && through >= furthest as u64)
    }

    fn confirmed_lane(&self, key: &(Vec<u8>, Vec<u8>, u64), now_ms: i64) -> ConfirmedLane {
        ConfirmedLane {
            due: self
                .confirmed_offers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .due(key, now_ms),
            bytes: 0,
        }
    }

    fn note_confirmed_lane(&self, key: (Vec<u8>, Vec<u8>, u64), lane: &ConfirmedLane, now_ms: i64) {
        if lane.bytes > 0 {
            self.confirmed_offers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .note(key, now_ms);
        }
    }
}
