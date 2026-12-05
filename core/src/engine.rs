//! Shared mesh state-machine decisions.
//!
//! Native code owns radios, sockets, HTTP, and lifecycle. This module owns
//! the decisions that must remain identical on Android and iOS: inbound
//! gating, relay acknowledgement safety, HELLO identity locking, and the
//! complete digest-time mule spray plan.

use std::collections::HashSet;

use crate::recipient_hints::FleetHint;
use crate::{
    compute_recipient_hint, encode_envelope_frame, fanout_msg_id, CarriedEnvelope,
    CoreCarriedCursor, CoreError, MessageOrigin, MessageStore, OutboundEnvelope,
    OutgoingReceiptEnvelope, KIND_ATTACHMENT_MANIFEST, KIND_FRIEND_DIRECTORY, KIND_FRIEND_REQUEST,
    KIND_GROUP_INVITE, KIND_INTRODUCED_FRIEND_REQUEST, KIND_KEM_KEY, KIND_LAN_ENDPOINT_HINT,
    KIND_PROFILE_SYNC, KIND_REACTION, KIND_RECEIPT, KIND_RELAY_UPDATE, KIND_ROSTER_GOSSIP,
    KIND_TEXT, MS_PER_DAY, RECEIPT_TYPE_DELIVERED,
};

/// Exact carried+recently-held `msg_id` count advertised in one outgoing
/// DIGEST (DESIGN.md §7.3's deferred bloom-filter stand-in). Single source of
/// truth for [`MessageStore::core_digest_advertised_msg_ids`] -- previously
/// duplicated Kotlin-side only as `DIGEST_CARRIED_MSG_IDS_LIMIT` (DTN
/// D2, DTN_TODOS.md §3.2): large enough to suppress blind resend of a
/// typical family-scale carry queue, still small enough to fit in one HELLO
/// sync over fragmented BLE.
const DIGEST_ADVERTISED_MSG_IDS_LIMIT: u64 = 512;

/// Most of [`DIGEST_ADVERTISED_MSG_IDS_LIMIT`] one device's *carried* ids may
/// occupy, leaving the rest for recently-held ones.
///
/// Without a cap the two halves compete and the carry queue always wins: a
/// phone acting as courier for the fleet carries more than the whole limit, so
/// it advertised carried ids only and *zero* consumed ids. Consumed ids are
/// the sole signal driving [`MessageStore::core_confirm_carried_deliveries`],
/// so the busiest phones — the ones whose mail is muled the most — never
/// proved receipt, and their couriers redelivered their 1:1 mail on every
/// HELLO until the envelopes aged out a week later. Reserving room means proof
/// of receipt can never be crowded out, however loaded the carry queue is.
const DIGEST_ADVERTISED_CARRIED_SHARE: u64 = 256;

/// How many recent day-numbers to hash a peer's UserID against when scoping
/// carried envelopes to them for D2's confirm-before-delete check
/// (DTN_TODOS.md §3.2; DESIGN.md §5.3 carry queue, §6.4 `recipient_hint`).
/// Single-sourced from [`crate::recipient_hints`] since the shells moved
/// their hint aggregation into core (FA15 follow-up); the rationale lives on
/// that module: `recipient_hint` is `BLAKE2b-8(UserID || day-number)` where
/// day-number is the envelope's *creation* day, and an unexpired envelope
/// was created at most [`crate::DEFAULT_EXPIRY_MS`] (7 days) ago, so hashing
/// today back through 7 days covers every day-salt a still-carried envelope
/// for this peer could use.
use crate::recipient_hints::CARRY_HINT_DAY_WINDOW_DAYS;

/// Relayd already clamps accepted envelopes to 30 days. Apply the same
/// ceiling before a P2P envelope can be opened, flooded, or persisted so an
/// attacker cannot manufacture effectively permanent carry rows.
pub const MAX_CARRY_FUTURE_MS: i64 = 30 * crate::MS_PER_DAY;

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreInboundGate {
    Dispatch,
    Seen,
    Expired,
    Rejected,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreInboundDisposition {
    Consumed,
    Carried,
    Expired,
    Seen,
    /// Envelope whose public header failed local validation (bad hop/expiry).
    /// Not ackable -- its header is invalid locally, but this device has not
    /// proven it was the sealed payload's sole true endpoint consumer (T4-01).
    Rejected,
    /// A message addressed to us that we opened but could NOT durably store
    /// (e.g. disk full, corrupt store). Unlike [`CoreInboundDisposition::Seen`]
    /// this is not a "already have it" dead end and unlike
    /// [`CoreInboundDisposition::Consumed`] nothing was persisted, so the
    /// shells must NOT record its `msg_id` as seen: the same envelope must
    /// re-present and re-dispatch on its next copy (T4-06). Never acked
    /// (`core_should_ack_inbound` returns `false`), so the relay copy — often
    /// the only copy — is preserved for that retry rather than deleted. The
    /// safety direction here is the same as `Carried`: churn is recoverable,
    /// deletion is not.
    Failed,
}

/// Decide whether an authenticated pairwise sender may dispatch this message
/// kind into application handlers. Cryptographic opening proves who signed a
/// payload, but it does not by itself make that identity an accepted contact.
///
/// Direct friend requests and ticket-bearing introduced friend requests are
/// the only onboarding kinds intentionally accepted from an unknown sender.
/// Every ordinary chat/control kind requires an accepted contact, except for
/// this device's own relay/fan-out copies. Unknown and group-only kinds fail
/// closed before either platform can write message or group state.
///
/// §8's self-sync kinds take the strictest branch of all, and take it first:
/// `sender_is_self` and nothing else. SYNC-3 makes a sync record a document
/// between one person's own devices, so "a contact sent me a sync record" is
/// never a legitimate event — a contact holding those bytes is either replaying
/// a record they could not open or is a compromised peer, and either way the
/// answer is no. Sealing already makes such a record unopenable
/// ([`crate::core_open_sync_record`] is the crypto half of the same rule); this
/// gate makes it unauthorized as well, so the person boundary does not rest on
/// one layer alone.
///
/// [`KIND_ROSTER_GOSSIP`] is the one roster-carrying kind on the ordinary
/// branch, and deliberately so: DL-3 gossip is a document a *contact* sends
/// about themselves, so it is admitted from an accepted contact exactly like
/// their profile or their relay-change notice, and refused from a stranger.
/// It is emphatically not an onboarding kind — a roster for somebody this
/// device has not friended has no contact row to be stored against and no
/// person root to be checked against, so accepting one from a stranger would
/// be filing an unverifiable document about an unknown person. Which of the
/// contact's own devices the roster may name is DL-1/DL-2/DL-4's question, not
/// this one's; the caller checks the narrower rule that a gossiped roster must
/// describe the person who sealed it before it reaches those rules at all.
#[uniffi::export]
pub fn core_pairwise_sender_authorized(
    kind: u8,
    sender_is_contact: bool,
    sender_is_self: bool,
) -> bool {
    if crate::core_is_sync_record_kind(kind) {
        return sender_is_self;
    }
    let recognized_pairwise_kind = matches!(
        kind,
        KIND_TEXT
            | KIND_RECEIPT
            | KIND_FRIEND_REQUEST
            | KIND_GROUP_INVITE
            | KIND_PROFILE_SYNC
            | KIND_FRIEND_DIRECTORY
            | KIND_INTRODUCED_FRIEND_REQUEST
            | KIND_LAN_ENDPOINT_HINT
            | KIND_RELAY_UPDATE
            | KIND_ROSTER_GOSSIP
            | KIND_KEM_KEY
            | KIND_ATTACHMENT_MANIFEST
            | KIND_REACTION
    );
    recognized_pairwise_kind
        && (sender_is_contact
            || sender_is_self
            || matches!(kind, KIND_FRIEND_REQUEST | KIND_INTRODUCED_FRIEND_REQUEST))
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct CoreRelayEnvelopeDisposition {
    pub relay_id: i64,
    /// Stable envelope id. Only consulted for [`CoreInboundDisposition::Seen`]
    /// items, to look up whether THIS device durably consumed this exact
    /// envelope -- either as a `messages` row or, for a kind that leaves
    /// none, in the consumed-hidden-kind set. See
    /// [`MessageStore::core_relay_ack_ids_with_consumed`].
    pub msg_id: Vec<u8>,
    pub disposition: CoreInboundDisposition,
    /// This fetched envelope's `recipient_hint` off the §6.4 header --
    /// whichever hint the fetch actually matched. Used by
    /// [`MessageStore::core_relay_ack_ids_with_consumed`] for two checks.
    /// First, to recognize a legacy shared-mailbox group row
    /// (`specs/group-relay-durability.md` §5.2): a hint that matches one of
    /// THIS device's imported groups' recent-day hints, as opposed to a
    /// per-member fan-out row (addressed to a member's own hint,
    /// indistinguishable on the wire from ordinary 1:1 mail). Second, for a
    /// SEEN row with no `messages` row behind it, to confirm the row is
    /// addressed to one of this device's OWN recent-day hints before the
    /// consumed-hidden-kind evidence may ack it.
    pub recipient_hint: Vec<u8>,
}

/// Exact frames to emit after accepting a peer's DIGEST.
///
/// The three lists remain separate for diagnostics, but are selected by one
/// core operation so neither platform can accidentally omit a traffic class.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct CoreDigestSprayPlan {
    pub carried_frames: Vec<Vec<u8>>,
    pub own_outbound_frames: Vec<Vec<u8>>,
    pub own_receipt_frames: Vec<Vec<u8>>,
    /// Hidden-kind msg_ids newly included for a peer that can't ack hidden
    /// kinds. The shell records these on the peer's router entry
    /// (`record_hidden_offered`) after sending, so the next plan for this
    /// session excludes them — the once-per-session re-spray bound. Empty
    /// when the peer advertised CAP_ACKS_HIDDEN_KINDS.
    pub offered_hidden_msg_ids: Vec<Vec<u8>>,
    /// Resume point for this link session's next carried-lane round: the last
    /// carried row this plan offered, or `None` if it offered none. The shell
    /// hands it straight back via `record_carried_progress`. It is offering
    /// bookkeeping only, never a delete signal.
    pub next_carried_cursor: Option<CoreCarriedCursor>,
    /// Whether the carried lane reached the tail of the queue this round --
    /// i.e. this peer has now been offered everything it is eligible for, so
    /// the lane can park until the re-walk cooldown elapses.
    pub carried_exhausted: bool,
    /// What each lane advertises and what it would cost, handed straight to
    /// [`crate::CoreSprayPolicy::admit_plan`]. That call suppresses, per lane,
    /// a set the peer was already offered inside the re-offer interval -- the
    /// 28 consecutive byte-identical sprays of issue #280. Computed here
    /// rather than in the shells so both platforms compare the same thing, and
    /// kept per lane rather than folded into one digest because the recorded
    /// shape was an invariant authored lane beside a carried lane walking a
    /// cursor: a union digest changes on every page turn and so suppresses
    /// nothing. See [`crate::CoreSprayLanePlan`].
    pub lanes: crate::CoreSprayPlanShape,
    /// Total sealed bytes this plan would put on the wire, across all lanes.
    /// Diagnostics: what the per-link burst allowance is actually charged is
    /// the admitted lanes' bytes, which `admit_plan` computes from `lanes`.
    pub plan_bytes: u64,
}

/// One relay-post row of a group message's per-member fan-out
/// (`specs/group-relay-durability.md` §4, DTN_TODOS.md N1). Deliberately
/// NOT [`CarriedEnvelope`], even though the fields coincide -- a fan-out row
/// is a relay-upload payload only; it is never enqueued into the local carry
/// queue. Every field here is copied onto the wire verbatim by
/// [`encode_envelope_frame`]/the relay POST body; see
/// [`core_group_fanout_rows`] for how each field is derived.
///
/// Named for the fan-out that first needed it, and reused unchanged by
/// `specs/multi-device-v1.md` §7's per-device fan-out
/// ([`core_device_fanout_rows`], [`MessageStore::core_outbound_relay_rows`]).
/// Reused rather than copied on purpose: a relay row is a relay row, and both
/// shells already have exactly one upload path for this shape -- a second
/// record would have bought a second upload path and nothing else.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct CoreGroupFanoutRow {
    pub msg_id: Vec<u8>,
    pub hop_ttl: u8,
    pub expiry: i64,
    pub recipient_hint: Vec<u8>,
    pub sealed: Vec<u8>,
}

/// Build the per-member relay-post row set for a group-addressed envelope
/// (`specs/group-relay-durability.md` §4.1/§4.2, approved 2026-07-17 in §7):
/// one row per entry of `member_user_ids`, **including the uploader itself**
/// (§7.2 -- multi-device readiness; today's cost is one small row the
/// uploader consumes and acks on its own next poll pass). Each row gets:
///
/// - `msg_id`: [`fanout_msg_id`] of `(original_msg_id, member_user_id)` --
///   distinct per member, deterministic across repeated calls so retries
///   (author re-upload, a different member's mule) converge on the same N
///   ids and dedupe server-side with no relay change.
/// - `recipient_hint`: [`compute_recipient_hint`] of `(member_user_id,
///   envelope_timestamp_ms)` -- the same daily-rotating hint 1:1 mail
///   already uses, so the member finds this row with the self-hints they
///   already poll/subscribe with. `envelope_timestamp_ms` should be the
///   ORIGINAL envelope's authored timestamp (not "now"), mirroring how a
///   1:1 [`OutboundEnvelope`]'s own `recipient_hint` is computed at
///   authoring time -- callers with only an envelope's `expiry` in hand
///   (e.g. a [`CarriedEnvelope`], which carries no `timestamp` field on the
///   wire) can reconstruct it as `expiry - DEFAULT_EXPIRY_MS`, since every
///   envelope this codebase authors uses [`crate::default_expiry`].
/// - `hop_ttl`, `expiry`, `sealed`: copied from the original envelope
///   unchanged -- fan-out changes addressing only, never crypto or hop
///   budget.
///
/// Caller supplies `member_user_ids` (typically [`crate::Group::member_user_ids`],
/// which is already deduplicated by [`crate::create_group`]/[`crate::rotate_group`]);
/// this function does not deduplicate or otherwise validate the list, and
/// does not touch the store -- it is a pure function so it stays trivially
/// unit-testable and re-callable without side effects.
#[uniffi::export]
pub fn core_group_fanout_rows(
    original_msg_id: Vec<u8>,
    member_user_ids: Vec<Vec<u8>>,
    hop_ttl: u8,
    expiry: i64,
    sealed: Vec<u8>,
    envelope_timestamp_ms: i64,
) -> Vec<CoreGroupFanoutRow> {
    member_user_ids
        .into_iter()
        .map(|member_user_id| CoreGroupFanoutRow {
            msg_id: fanout_msg_id(original_msg_id.clone(), member_user_id.clone()),
            hop_ttl,
            expiry,
            recipient_hint: compute_recipient_hint(member_user_id, envelope_timestamp_ms),
            sealed: sealed.clone(),
        })
        .collect()
}

/// [`core_group_fanout_rows`] for a carried envelope, which has no
/// `timestamp` field on the wire: reconstructs the authoring timestamp as
/// `expiry - DEFAULT_EXPIRY_MS`, valid because every envelope this codebase
/// authors uses [`crate::default_expiry`] (see the sibling's doc). Kept in
/// core so neither shell hand-rolls the reconstruction.
#[uniffi::export]
pub fn core_group_fanout_rows_for_carried(
    original_msg_id: Vec<u8>,
    member_user_ids: Vec<Vec<u8>>,
    hop_ttl: u8,
    expiry: i64,
    sealed: Vec<u8>,
) -> Vec<CoreGroupFanoutRow> {
    core_group_fanout_rows(
        original_msg_id,
        member_user_ids,
        hop_ttl,
        expiry,
        sealed,
        expiry - crate::DEFAULT_EXPIRY_MS,
    )
}

/// [`core_group_fanout_rows`]'s per-DEVICE twin (`specs/multi-device-v1.md`
/// §7): one row per entry of `device_ids`, each addressed to that device's own
/// routing namespace.
///
/// The two functions are deliberately the same shape, because §7 asks for
/// exactly that -- "mirror the group fan-out machinery, per recipient device"
/// -- and they differ in exactly the two derivations that make a row findable
/// and deletable by one device rather than by one person:
///
/// - `msg_id`: [`crate::device_fanout_msg_id`] rather than
///   [`fanout_msg_id`], a disjoint id space with its own prologue, so a device
///   row and a group row for the same original can never collide.
/// - `recipient_hint`: the daily hint of
///   [`crate::core_device_namespace_id`]`(person_id, device_id)` rather than
///   of a bare id -- the hint that device polls under
///   ([`crate::recent_device_hints_for`]) and no one else does.
///
/// `hop_ttl`, `expiry` and `sealed` are copied unchanged, as in the group
/// case: fan-out changes addressing only, never crypto or hop budget. §6 is
/// what makes one sealed body legitimate across a person's devices -- the
/// inbox key is person-scoped, so every row of a fan-out to one person carries
/// identical bytes and only the addressing differs.
///
/// Pure, undeduplicated, and store-free, for the same reasons its group twin
/// is: callers re-plan it on retry and the ids converge.
///
/// **What it costs.** Every row carries the whole sealed body — §6 gives the
/// person one inbox key, so the bytes are identical and only the addressing
/// differs — which makes the relay cost of one 1:1 message
/// `fleet_size × sealed_len`, linear in the recipient's device count and paid
/// out of the family's shared relay budget. That is the price of per-device
/// deletability, and it is deliberately bounded rather than open-ended:
/// [`crate::DEVICE_HARD_CAP`] bounds the multiplier and
/// [`RELAY_MAX_ENVELOPE_SEALED_BYTES`] bounds the body.
/// `a_max_cap_fanout_fits_the_family_relay_budget` states the worst case
/// against the two relayd constants mirrored below, so widening either cap has
/// to be a deliberate edit with the arithmetic in front of it.
#[uniffi::export]
pub fn core_device_fanout_rows(
    original_msg_id: Vec<u8>,
    person_id: Vec<u8>,
    device_ids: Vec<Vec<u8>>,
    hop_ttl: u8,
    expiry: i64,
    sealed: Vec<u8>,
    envelope_timestamp_ms: i64,
) -> Vec<CoreGroupFanoutRow> {
    device_ids
        .into_iter()
        .map(|device_id| CoreGroupFanoutRow {
            msg_id: crate::device_fanout_msg_id(original_msg_id.clone(), device_id.clone()),
            hop_ttl,
            expiry,
            recipient_hint: compute_recipient_hint(
                crate::core_device_namespace_id(person_id.clone(), device_id),
                envelope_timestamp_ms,
            ),
            sealed: sealed.clone(),
        })
        .collect()
}

/// relayd's `MAX_ENVELOPE_SEALED_BYTES`, mirrored here for the same reason
/// [`crate::RELAY_MAX_FETCH_HINTS`] is: the thing that multiplies the cost
/// ([`core_device_fanout_rows`]) is built in core, while the budget it has to
/// fit inside is a server rule. relayd's own test suite asserts the copies are
/// equal, so neither can drift silently.
pub const RELAY_MAX_ENVELOPE_SEALED_BYTES: u64 = 512 * 1024;
/// relayd's `DEFAULT_FAMILY_QUOTA_BYTES` — the sum of sealed bytes one family
/// token may hold at once.
pub const RELAY_FAMILY_QUOTA_BYTES: u64 = 256 * 1024 * 1024;
/// relayd's `DEFAULT_RATE_BYTES_PER_MIN` — how fast one family token may push
/// bytes in.
pub const RELAY_RATE_BYTES_PER_MIN: u64 = 64 * 1024 * 1024;

/// No-gossip-reinjection classifier for relay-sourced group mail
/// (`specs/group-relay-durability.md` §4.3): returns whether
/// `recipient_hint` is one of THIS device's own recent-day hints -- i.e.
/// the fetched row is a per-member fan-out copy addressed to us. A group
/// message consumed from such a row must NOT be re-flooded into gossip or
/// force-carried: the relay fan-out already addresses every member durably,
/// and re-injecting it under the fan-out `msg_id` would give the same
/// content a second flood identity (the mesh flood of the ORIGINAL id still
/// happens from the author's BLE side, unchanged). Legacy group-hint rows
/// return `false` here and keep today's flood+carry behavior. Same
/// [`CARRY_HINT_DAY_WINDOW_DAYS`] window as every other hint check.
#[uniffi::export]
pub fn core_is_own_fanout_hint(recipient_hint: Vec<u8>, own_user_id: Vec<u8>, now_ms: i64) -> bool {
    (0..=CARRY_HINT_DAY_WINDOW_DAYS).any(|days_ago| {
        compute_recipient_hint(own_user_id.clone(), now_ms - days_ago * MS_PER_DAY)
            == recipient_hint
    })
}

/// Inbound flood-dedupe, expiry, and public-header resource gate
/// (DESIGN.md §5.3).
///
/// `is_new_msg_id` must come from a non-mutating check
/// ([`crate::SeenIds::contains`]), never from [`crate::SeenIds::check_and_record`]
/// -- see DTN D4 / `gossip.rs` module docs. The caller is responsible for
/// calling [`crate::SeenIds::record`] itself, and only once the envelope has
/// reached a terminal handled state (consumed, carried, expired-drop, or
/// relayed-onward-only). Invariant: an envelope whose durable handling
/// failed must be re-presentable; an envelope that was handled (even by
/// deliberate drop, e.g. the `Expired` arm below) must be deduped.
#[uniffi::export]
pub fn core_inbound_gate(
    is_new_msg_id: bool,
    hop_ttl: u8,
    expiry_ms: i64,
    now_ms: i64,
) -> CoreInboundGate {
    if !is_new_msg_id {
        CoreInboundGate::Seen
    } else if expiry_ms <= now_ms {
        CoreInboundGate::Expired
    } else if hop_ttl > crate::DEFAULT_HOP_TTL
        || expiry_ms > now_ms.saturating_add(MAX_CARRY_FUTURE_MS)
    {
        CoreInboundGate::Rejected
    } else {
        CoreInboundGate::Dispatch
    }
}

/// Whether a relay-fetched envelope with this disposition may be acked
/// (deleted from the relay mailbox) on the strength of the disposition
/// alone.
///
/// [`CoreInboundDisposition::Consumed`] (it was ours to open, and we did) is
/// the only disposition safe to remove this way. A `Rejected` envelope is
/// not ackable: its public header is invalid locally, but this device has not
/// proven it was the sealed payload's sole true endpoint consumer.
/// [`CoreInboundDisposition::Carried`] must NOT be acked: relay
/// proxy-polling means we may have fetched a contact's envelope on their
/// behalf, and the relay copy is the durable fallback until the real
/// recipient (or another proxy) fetches and consumes it -- deleting it here
/// would silently drop the message. [`CoreInboundDisposition::Failed`]
/// (durable storage of a message that was ours failed) is likewise never
/// acked, so the relay copy survives for the retry. [`CoreInboundDisposition::Seen`] also
/// returns `false` here, but it is NOT necessarily a dead end: see
/// [`core_consumed_seen_is_ackable_with_hidden`] and
/// [`MessageStore::core_relay_ack_ids_with_consumed`] for the two narrow,
/// independently store-verified cases where a Seen copy is still safe to
/// ack -- this function alone can't tell, since it has no store access.
///
/// **`Expired` is deliberately NOT ackable (ACK-02).** The `Expired`
/// disposition is set by [`MessageStore::ingest_relay_page`] purely from the
/// *client's* wall clock (`expiry_ms <= now_ms`), with no proof this device
/// ever consumed the row. Acking it would let a single phone whose clock is
/// fast or has jumped forward (a bad restore, a manual clock set, an NTP
/// step) issue a server DELETE for still-live mail in a shared family
/// mailbox, dropping it for every family member whose clock is correct. A
/// server delete is irreversible; a client clock is not authority over it.
/// Genuinely expired rows are still cleaned up -- `relayd` prunes by its own
/// server clock (`relayd/src/lib.rs` `prune_expired_on`), which is the single
/// authority for expiry-based deletion. Client expiry-acking was therefore
/// redundant as well as unsafe. A row this device *both* expired *and*
/// durably consumed still acks -- but on its `Consumed` disposition, not its
/// expiry, so the durable-consumption proof is what authorizes the delete.
///
/// A `Consumed` group envelope was historically ackable here even though
/// this device is only ONE of several endpoint consumers of the family's
/// shared relay mailbox (DTN_TODOS.md N1). That hole is now CLOSED, but not
/// by this function: per-member fan-out (`specs/group-relay-durability.md`)
/// makes a `Consumed` group fetch correct to ack again, by giving every
/// member their own row -- and [`MessageStore::core_relay_ack_ids_with_consumed`]
/// additionally withholds the ack for the narrow legacy case (a `Consumed`
/// fetch under a group's own shared hint, not a per-member fan-out hint).
/// This function alone has no store access and so cannot make that
/// distinction; it is unchanged.
///
/// Safety invariant (applies to this function and
/// [`consumed_seen_is_ackable`] alike): never ack a relay copy unless THIS
/// device was the envelope's sole true endpoint consumer; when in doubt,
/// don't ack. Re-fetch churn is recoverable; a deleted relay copy is not.
#[uniffi::export]
pub fn core_should_ack_inbound(disposition: CoreInboundDisposition) -> bool {
    disposition == CoreInboundDisposition::Consumed
}

/// Ack ids among `items` using [`core_should_ack_inbound`] alone -- i.e.
/// Consumed/Expired only. Deliberately does not know about the
/// consumed-SEEN rule (it has no store access to check it): a caller that
/// can look up message origins should prefer
/// [`MessageStore::core_relay_ack_ids_with_consumed`] instead, which folds
/// this same rule in and additionally acks the narrow SEEN cases covered by
/// [`core_consumed_seen_is_ackable_with_hidden`].
#[uniffi::export]
pub fn core_relay_ack_ids(items: Vec<CoreRelayEnvelopeDisposition>) -> Vec<i64> {
    items
        .into_iter()
        .filter(|item| core_should_ack_inbound(item.disposition))
        .map(|item| item.relay_id)
        .collect()
}

/// Narrow follow-up check for a relay-fetched envelope that deduped as
/// [`CoreInboundDisposition::Seen`]: [`core_should_ack_inbound`] can't vouch
/// for it (dedupe happens before a disposition is re-derived, so Seen alone
/// doesn't say what the *original* handling was), but the message store can
/// independently answer "did THIS device actually consume a copy of this
/// exact `msg_id`, as a 1:1 message addressed to us and to us alone?"
///
/// `origin` is [`MessageStore::message_origin_by_msg_id`]'s result for the
/// envelope's `msg_id`, or `None` if no durable accepted/quarantined record
/// exists. Such evidence exists for kinds that persist a `msg_id`:
/// 1:1/group text, attachment manifests, reactions, and group metadata, plus
/// our own authored outbound messages. Of those, exactly one shape is
/// ackable -- a 1:1 incoming record, recognizable by the local storage
/// convention that a 1:1 chat is keyed by the other party, so
/// `chat_id == sender_user_id`:
///
/// - `origin` is `None` -> NOT ackable *on this evidence*. Either we never
///   consumed and retained it (merely muled/flooded a copy -- the relay copy
///   is the real recipient's durable fallback), or it was a hidden kind -- receipts,
///   profile sync, friend requests/directory, group invites, LAN endpoint
///   hints, relay-change notices -- which are stored (if at all) via the
///   plain `insert_message` path that never records a `msg_id`. Hidden kinds
///   leave no `messages` row tying a specific `msg_id` to "we consumed it",
///   which is why they get a second, purpose-built evidence source instead:
///   [`MessageStore::core_record_consumed_hidden_msg_id`], folded in by
///   [`core_consumed_seen_is_ackable_with_hidden`]. This function stays
///   `false` here so the `messages`-row rule remains readable on its own.
/// - `sender_user_id == own_user_id` -> NOT ackable. Our own outbound
///   message echoing back (own outbound `msg_id`s are seeded into the
///   gossip-dedupe set at startup, so a relay copy of our own envelope
///   always dedupes as Seen): that relay copy exists *for the recipient*,
///   and deleting it would silently drop their only remaining way to fetch
///   the message.
/// - `chat_id != sender_user_id` -> a GROUP record -> NOT ackable. This SEEN
///   copy means we already durably retained a copy of this exact `msg_id`
///   as an accepted or quarantined group message -- almost always over BLE
///   first, with the relay fetch re-presenting the SAME `msg_id` a moment
///   later and deduping to SEEN. The relay copy in that shape is always the
///   per-member fan-out row this device's own self-hint addresses
///   (`specs/group-relay-durability.md`
///   §4.3), which SHOULD be acked -- but it already was, on the ORIGINAL
///   fetch that produced the CONSUMED disposition and the `messages` row
///   this function is now looking up; there is no second ack to grant here.
///   Left `false` for the same "when in doubt, don't ack" reason as the
///   other un-ackable shapes above: this function has no way to tell a
///   fan-out row's SEEN re-presentation (already acked once, nothing left
///   to do) apart from a legacy shared group-hint row's SEEN
///   re-presentation (must never be acked -- other members still need it,
///   per [`MessageStore::core_relay_ack_ids_with_consumed`]'s legacy-row
///   rule), and returning `false` is safe for both.
/// - Otherwise (row exists, sender is someone else, `chat_id ==
///   sender_user_id`) -> a 1:1 message sealed to us that we stored -> this
///   device was the envelope's sole true endpoint consumer -> ackable.
///
/// Safety invariant, stated verbatim (DTN_TODOS.md §3.1): "never ack a
/// relay copy unless THIS device was the envelope's sole true endpoint
/// consumer; when in doubt, don't ack."
///
/// The `origin is None` arm above is no longer the whole story for hidden
/// kinds: they still leave no `messages` row, but this device now records
/// their consumption separately, under the identical sole-consumer rule. See
/// [`core_consumed_seen_is_ackable_with_hidden`], which is what
/// [`MessageStore::core_relay_ack_ids_with_consumed`] actually calls; this
/// function remains the `messages`-row half of that decision, unchanged.
#[uniffi::export]
pub fn core_consumed_seen_is_ackable(origin: Option<MessageOrigin>, own_user_id: Vec<u8>) -> bool {
    match origin {
        Some(origin) => {
            origin.sender_user_id != own_user_id && origin.chat_id == origin.sender_user_id
        }
        None => false,
    }
}

/// The complete consumed-SEEN decision: [`core_consumed_seen_is_ackable`]'s
/// `messages`-row evidence, OR the consumed-hidden-kind evidence this device
/// records for the kinds that leave no such row.
///
/// Why a second evidence source exists at all: receipts (two per message,
/// delivered + read), profile sync, the friend directory, LAN endpoint hints,
/// relay-change notices, group invites and friend requests are all delivered
/// through paths that persist no `msg_id`
/// ([`crate::core_kind_persists_msg_id_row`]). Flooding means a phone
/// normally consumes them over Bluetooth first and only meets the relay copy
/// later, as a SEEN dedupe -- with no row to vouch for it, so the copy sat in
/// the mailbox until its 7-day expiry. In a real family mailbox that is most
/// of the rows.
///
/// The decision table, in full:
///
/// - `origin` is `Some(..)` -> exactly [`core_consumed_seen_is_ackable`]'s
///   answer, unchanged: a durably retained 1:1 incoming envelope from someone
///   else is ackable; our own outbound echo and a group record are not. The
///   hidden-kind evidence is deliberately not consulted in this arm -- an
///   envelope cannot be both, and if a store ever disagreed with itself the
///   un-acking answer is the one to keep.
/// - `origin` is `None` AND `recorded_consumed_hidden` AND
///   `hint_is_own_self_hint` -> ackable. All three are required:
///   `recorded_consumed_hidden` means this device opened the envelope with
///   its OWN pairwise key and consumed it (never muled it, never opened it
///   with a shared group key), and `hint_is_own_self_hint` means the row the
///   relay just handed back is addressed to one of this device's own
///   backward-window hints, so it is a 1:1 row with exactly one reader rather
///   than a shared group row that other members still need.
/// - anything else -> NOT ackable, exactly as before.
///
/// Safety invariant, restated because this function is where it now binds:
/// never ack a relay copy unless THIS device was the envelope's sole true
/// endpoint consumer; when in doubt, don't ack. Re-fetch churn is
/// recoverable; a deleted relay copy is not.
#[uniffi::export]
pub fn core_consumed_seen_is_ackable_with_hidden(
    origin: Option<MessageOrigin>,
    own_user_id: Vec<u8>,
    recorded_consumed_hidden: bool,
    hint_is_own_self_hint: bool,
) -> bool {
    if origin.is_some() {
        return core_consumed_seen_is_ackable(origin, own_user_id);
    }
    recorded_consumed_hidden && hint_is_own_self_hint
}

/// A link may establish its identity once. Repeating the same HELLO is
/// harmless; changing identity on an authenticated link is rejected.
#[uniffi::export]
pub fn core_hello_identity_matches(
    current_user_id: Option<Vec<u8>>,
    hello_user_id: Vec<u8>,
) -> bool {
    current_user_id.is_none_or(|current| current == hello_user_id)
}

fn frame_carried(envelope: CarriedEnvelope) -> Vec<u8> {
    encode_envelope_frame(
        envelope.msg_id,
        envelope.hop_ttl,
        envelope.expiry,
        envelope.recipient_hint,
        envelope.sealed,
    )
}

fn frame_outbound(envelope: OutboundEnvelope) -> Vec<u8> {
    encode_envelope_frame(
        envelope.msg_id,
        envelope.hop_ttl,
        envelope.expiry,
        envelope.recipient_hint,
        envelope.sealed,
    )
}

fn frame_receipt(envelope: OutgoingReceiptEnvelope) -> Vec<u8> {
    encode_envelope_frame(
        envelope.msg_id,
        envelope.hop_ttl,
        envelope.expiry,
        envelope.recipient_hint,
        envelope.sealed,
    )
}

/// Summarise one spray lane: what it advertises, and what it would cost.
///
/// Split per lane rather than folded into one figure because
/// [`crate::CoreSprayPolicy::admit_plan`] suppresses per lane -- see
/// [`crate::CoreSprayLanePlan`] for why the union is the wrong unit.
fn lane_plan<'a, I>(rows: I) -> crate::CoreSprayLanePlan
where
    I: Iterator<Item = (&'a Vec<u8>, &'a Vec<u8>)>,
{
    let mut msg_ids: Vec<&[u8]> = Vec::new();
    let mut bytes = 0_u64;
    for (msg_id, sealed) in rows {
        msg_ids.push(msg_id.as_slice());
        bytes = bytes.saturating_add(sealed.len() as u64);
    }
    crate::CoreSprayLanePlan {
        set_digest: crate::spray_policy::spray_set_digest(msg_ids),
        bytes,
    }
}

fn select_own_outbound(
    pending_by_recipient: Vec<Vec<OutboundEnvelope>>,
    peer_known_msg_ids: &HashSet<Vec<u8>>,
    now_ms: i64,
    budget_bytes: u64,
) -> Vec<OutboundEnvelope> {
    let mut selected = Vec::new();
    let mut used = 0_u64;
    'recipients: for pending in pending_by_recipient {
        for envelope in pending {
            if envelope.expiry <= now_ms || peer_known_msg_ids.contains(&envelope.msg_id) {
                continue;
            }
            let size = envelope.sealed.len() as u64;
            if used.saturating_add(size) > budget_bytes {
                break 'recipients;
            }
            used += size;
            selected.push(envelope);
        }
    }
    selected
}

fn select_own_receipts(
    pending: Vec<OutgoingReceiptEnvelope>,
    peer_user_id: &[u8],
    peer_known_msg_ids: &HashSet<Vec<u8>>,
    now_ms: i64,
    budget_bytes: u64,
) -> Vec<OutgoingReceiptEnvelope> {
    let mut selected = Vec::new();
    let mut used = 0_u64;
    for envelope in pending {
        if envelope.recipient_user_id == peer_user_id
            || envelope.expiry <= now_ms
            || peer_known_msg_ids.contains(&envelope.msg_id)
        {
            continue;
        }
        let size = envelope.sealed.len() as u64;
        if used.saturating_add(size) > budget_bytes {
            break;
        }
        used += size;
        selected.push(envelope);
    }
    selected
}

#[uniffi::export]
impl MessageStore {
    /// Build the complete digest-time mule spray in one place.
    ///
    /// This deliberately includes all three canonical classes: foreign
    /// carried traffic, this device's pending pairwise traffic to other
    /// contacts, and pending receipts owed to other contacts.
    ///
    /// Every class is budgeted per encounter, foreign carry included
    /// (`carried_budget_bytes`). A phone that has been muling for a busy fleet
    /// can be holding megabytes for third parties; offering all of it at once
    /// down a BLE link's single FIFO queues everything behind it for minutes,
    /// live replies to real contacts included. The cut bounds only what is
    /// OFFERED this round -- the carry queue itself is untouched, and D8's
    /// 3-5 minute re-digest offers the *next* page on the next round, so a
    /// backlog is walked rather than dropped -- `carried_cursor` /
    /// `next_carried_cursor` carry the resume point between rounds of one
    /// link session. Before it existed each round re-read from the oldest row,
    /// so a store larger than one round's budget re-offered its head forever
    /// and its young tail starved. Removal of a carried copy remains gated on
    /// digest-proof of receipt ([`Self::core_confirm_carried_deliveries`]);
    /// nothing here acks.
    // This is a frozen UniFFI ABI used by both mobile shells. Its fields are
    // intentionally flat so callers do not need a second exported request
    // record merely to forward the digest frame's independent wire fields.
    #[allow(clippy::too_many_arguments)]
    pub fn core_digest_spray_plan(
        &self,
        own_user_id: Vec<u8>,
        peer_user_id: Vec<u8>,
        peer_hints: Vec<Vec<u8>>,
        peer_known_msg_ids: Vec<Vec<u8>>,
        now_ms: i64,
        carried_budget_bytes: u64,
        own_outbound_budget_bytes: u64,
        own_receipt_budget_bytes: u64,
        receipt_query_limit: u64,
        // The hidden spray kinds this peer's DELIVERED watermark can be
        // trusted to advance past (`MeshRouterCore::peer_acked_hidden_kinds`).
        // A kind absent here is bounded to one offer per link session; a kind
        // present is governed by the watermark like everything else. Empty for
        // a pre-HELLO2 peer, which advertises nothing.
        peer_acks_hidden_kinds: Vec<u8>,
        hidden_already_offered: Vec<Vec<u8>>,
        carried_cursor: Option<CoreCarriedCursor>,
    ) -> Result<CoreDigestSprayPlan, CoreError> {
        // §9.4: a device between "the channel is confirmed" and "the roster head
        // is acknowledged" may not advertise ANYTHING, and a digest spray is the
        // loudest advertisement this device makes — it announces what it holds,
        // what it carries for others, and that it is here at all. Empty rather
        // than an error, matching the hint builders: the honest refusal for a
        // path whose whole output is "here is what I have to offer" is having
        // nothing to offer.
        if !self.link_gate_allows(crate::device_link::activation::CoreLinkGatedAction::Advertise)? {
            return Ok(CoreDigestSprayPlan {
                carried_frames: Vec::new(),
                own_outbound_frames: Vec::new(),
                own_receipt_frames: Vec::new(),
                offered_hidden_msg_ids: Vec::new(),
                // Not `carried_cursor`: a device that offered nothing has not
                // walked anywhere, so the next round starts where this one did.
                next_carried_cursor: None,
                carried_exhausted: false,
                // Built through the same helper the real plan uses, so a
                // silenced device's lane shape is byte-identical to a device
                // that genuinely had nothing to offer -- and the spray policy
                // cannot tell the two apart or treat them differently.
                lanes: crate::CoreSprayPlanShape {
                    carried: lane_plan(std::iter::empty()),
                    own_outbound: lane_plan(std::iter::empty()),
                    own_receipts: lane_plan(std::iter::empty()),
                },
                plan_bytes: 0,
            });
        }
        self.prune_expired_carried(now_ms)?;
        // The row ceiling is core's own, not a shell parameter: it is a
        // property of what a link can absorb in one round, and the shells have
        // no business tuning it per call.
        let carried = self.carried_envelopes_for_peer_sync(
            peer_hints,
            peer_known_msg_ids.clone(),
            now_ms,
            carried_budget_bytes,
            crate::store::DEFAULT_CARRIED_PAGE_MAX_ROWS,
            carried_cursor,
        )?;
        let known: HashSet<Vec<u8>> = peer_known_msg_ids.into_iter().collect();
        // A hidden kind never advances the watermark of a peer that does not
        // advertise the bit for *that kind*, so `lamport > delivered_through`
        // re-selects it on every digest for the full 7-day expiry (the
        // mixed-version resend chatter). Toward such a peer each hidden
        // envelope of that kind is offered once per link session: the shell
        // feeds back what was already offered and records what this plan newly
        // includes. Kinds the peer does advertise are untouched.
        let acked_hidden_kinds: HashSet<u8> = peer_acks_hidden_kinds.into_iter().collect();
        let hidden_offered: HashSet<Vec<u8>> = hidden_already_offered.into_iter().collect();
        let mut offered_hidden_msg_ids = Vec::new();

        // FC2: fetch each contact's pending backlog with the exclusion
        // (known_msg_ids/expiry) already applied in SQL, and only up to
        // however much of the shared `own_outbound_budget_bytes` is still
        // left after earlier contacts -- so once the budget is spent, later
        // contacts' ciphertext is never pulled into memory at all, instead
        // of (as before) fetching every pending envelope for every contact
        // up front and only then discarding the ones the budget excludes.
        // `select_own_outbound` below still re-runs its exact greedy
        // selection over the assembled (now pre-bounded) result, so it
        // remains the single source of truth for which envelopes are
        // chosen and in what order -- this loop only changes how much
        // ciphertext gets read to arrive at the same answer.
        let mut pending_by_recipient = Vec::new();
        let mut remaining_outbound_budget = own_outbound_budget_bytes;
        for contact in self.list_contacts()? {
            if contact.user_id == peer_user_id {
                continue;
            }
            let delivered_through = self.receipt_through(
                contact.user_id.clone(),
                own_user_id.clone(),
                RECEIPT_TYPE_DELIVERED,
            )?;
            let (contact_pending, exhausted) = self.outbound_envelopes_after_budgeted(
                contact.user_id,
                own_user_id.clone(),
                delivered_through,
                &known,
                now_ms,
                remaining_outbound_budget,
            )?;
            let contact_pending: Vec<_> = contact_pending
                .into_iter()
                .filter(|envelope| {
                    if acked_hidden_kinds.contains(&envelope.kind)
                        || !crate::protocol::core_is_hidden_spray_kind(envelope.kind)
                    {
                        return true;
                    }
                    if hidden_offered.contains(&envelope.msg_id) {
                        return false;
                    }
                    offered_hidden_msg_ids.push(envelope.msg_id.clone());
                    true
                })
                .collect();
            for envelope in &contact_pending {
                remaining_outbound_budget =
                    remaining_outbound_budget.saturating_sub(envelope.sealed.len() as u64);
            }
            pending_by_recipient.push(contact_pending);
            if exhausted {
                break;
            }
        }

        let own_outbound = select_own_outbound(
            pending_by_recipient,
            &known,
            now_ms,
            own_outbound_budget_bytes,
        );
        let own_receipts = select_own_receipts(
            self.pending_relay_outgoing_receipt_envelopes(receipt_query_limit, now_ms, vec![])?,
            &peer_user_id,
            &known,
            now_ms,
            own_receipt_budget_bytes,
        );

        // select_own_outbound can drop a filtered-in envelope again on the
        // shared budget; only report msg_ids that actually made the plan, so
        // a budget-evicted hidden envelope stays eligible next digest.
        let selected_ids: HashSet<&Vec<u8>> = own_outbound.iter().map(|e| &e.msg_id).collect();
        offered_hidden_msg_ids.retain(|id| selected_ids.contains(id));

        // Identify each lane's advertised set before the rows are consumed
        // into frames. Sealed bytes (not frame bytes) are what every budget in
        // this function is denominated in, so the charge reported to the spray
        // policy uses the same unit as the budgets it spent.
        let lanes = crate::CoreSprayPlanShape {
            carried: lane_plan(carried.rows.iter().map(|row| (&row.msg_id, &row.sealed))),
            own_outbound: lane_plan(own_outbound.iter().map(|row| (&row.msg_id, &row.sealed))),
            own_receipts: lane_plan(own_receipts.iter().map(|row| (&row.msg_id, &row.sealed))),
        };
        let plan_bytes = lanes
            .carried
            .bytes
            .saturating_add(lanes.own_outbound.bytes)
            .saturating_add(lanes.own_receipts.bytes);

        Ok(CoreDigestSprayPlan {
            carried_frames: carried.rows.into_iter().map(frame_carried).collect(),
            own_outbound_frames: own_outbound.into_iter().map(frame_outbound).collect(),
            own_receipt_frames: own_receipts.into_iter().map(frame_receipt).collect(),
            offered_hidden_msg_ids,
            next_carried_cursor: carried.next,
            carried_exhausted: carried.exhausted,
            lanes,
            plan_bytes,
        })
    }

    /// Build the exact `recent_msg_id` list this device advertises in its
    /// outgoing DIGEST (DESIGN.md §7.3; DTN_TODOS.md §3.2, D2
    /// mule-drain-confirm): carried entries first, capped at
    /// [`DIGEST_ADVERTISED_CARRIED_SHARE`], then recently *held*
    /// message-stream ids ([`MessageStore::recent_consumed_msg_ids`] -- both
    /// consumed incoming AND our own authored messages) filling the rest,
    /// bounded to [`DIGEST_ADVERTISED_MSG_IDS_LIMIT`] total. No wire-format
    /// change: the DIGEST frame's `recent_msg_id` list already carries
    /// arbitrary content (`protocol.rs`'s DIGEST frame docs), and both
    /// consumers treat it as a plain known-set.
    ///
    /// This is also the proof-of-receipt half of D2: a mule still holding
    /// our envelope in its carry queue learns, on our next digest, that we
    /// already have it -- see [`Self::core_confirm_carried_deliveries`] for
    /// the other half, which acts on this same list from the peer's side.
    ///
    /// The two limits exist because a heavily loaded phone used to advertise
    /// nothing useful: the carried half filled the whole list with a frozen
    /// window over its *oldest* rows (which its own eviction may already have
    /// deleted) and starved out the consumed ids that are the only proof of
    /// receipt. Hence the reserved share here plus
    /// [`MessageStore::carried_msg_ids_desc`]'s newest-first order.
    pub fn core_digest_advertised_msg_ids(&self) -> Result<Vec<Vec<u8>>, CoreError> {
        let carried = self.carried_msg_ids_desc(DIGEST_ADVERTISED_CARRIED_SHARE)?;
        let remaining = DIGEST_ADVERTISED_MSG_IDS_LIMIT.saturating_sub(carried.len() as u64);
        if remaining == 0 {
            return Ok(carried);
        }
        let mut advertised = carried;
        advertised.extend(self.recent_consumed_msg_ids(remaining)?);
        Ok(advertised)
    }

    /// Confirm-before-delete muling (DTN_TODOS.md §3.2, D2
    /// mule-drain-confirm): removes our carried copy of a 1:1 envelope
    /// addressed to `peer_user_id` once the peer's OWN digest proves they
    /// already have it. `peer_known_msg_ids` is the `recent_msg_id` field
    /// off their DIGEST frame (built by their own
    /// [`Self::core_digest_advertised_msg_ids`]), which as of D2 includes
    /// not just what they carry but also what they've recently consumed or
    /// authored -- so a message they actually received shows up here even
    /// though a true recipient never carries what it consumes; without that,
    /// this function would never fire for genuinely delivered mail.
    ///
    /// Scoped to `peer_user_id`'s own recent-day `recipient_hint`s
    /// ([`compute_recipient_hint`] over the trailing
    /// [`CARRY_HINT_DAY_WINDOW_DAYS`] days) -- deliberately NEVER a group's
    /// hints. Group-addressed carries have a separate mule-until-opened
    /// lifecycle (DESIGN.md §5.3/§6.5: a mule keeps muling group traffic for
    /// other members even after any one member has it, since the group's
    /// digest-recentMsgIds signal is about that ONE member, not "every
    /// member has it"), so scoping this query to only the peer's own 1:1
    /// hints already excludes every group-hint carry without needing an
    /// extra guard.
    ///
    /// Invariant (DTN_TODOS.md §3.2, verbatim): worst case of a dropped
    /// mid-transfer link is a harmless duplicate resend (the peer's seen-ID
    /// set / message store dedupes it), never a lost envelope; an envelope
    /// whose confirming digest never arrives still ages out normally via
    /// [`Self::prune_expired_carried`] -- unaffected here, since
    /// [`Self::carried_envelopes_for_hints`] already excludes anything past
    /// its own `expiry` as of `now_ms`.
    ///
    /// **Authenticated-peer gate (CARRY-02).** Removing a carried row is a
    /// destructive, irreversible action: for multi-hop-muled 1:1 mail this
    /// device may hold the *sole* remaining copy, so a wrongful removal is a
    /// silent, targeted denial of delivery. It may therefore be driven only
    /// by an *authenticated* peer identity. `peer_authenticated` must be
    /// `true` only when the `peer_user_id`/`peer_known_msg_ids` pair came from
    /// a cryptographically bound source: a Noise-authenticated LAN session
    /// whose static key matched an accepted contact (`lan_session.rs`), or a
    /// signed delivery receipt. It must be `false` for anything a peer merely
    /// *claimed* -- above all a bare BLE HELLO/DIGEST, which is unauthenticated
    /// cleartext link chatter (`protocol.rs`): the `user_id` it names and the
    /// `msg_id`s it advertises are unsigned and trivially spoofable, so a
    /// forged HELLO claiming a victim's `user_id` plus an observed `msg_id`
    /// must never be able to make a mule delete that victim's mail.
    ///
    /// When `peer_authenticated` is `false` this call removes nothing and
    /// returns 0. That is not a lost suppression: an unauthenticated peer's
    /// advertised ids are still honoured *ephemerally* for the encounter by
    /// [`Self::core_digest_spray_plan`], which excludes `peer_known_msg_ids`
    /// from what it offers -- so a lying peer can at most decline the mail it
    /// falsely claims to hold, never destroy this device's durable copy of it.
    /// Only an authenticated confirm retires (removes) a carried row.
    ///
    /// A confirm needs no fix-up of any lane's offering cursor
    /// ([`crate::CoreMeshRouterState::carried_lane_for`]). The cursor is a
    /// `(received_at, msg_id)` keyset value, so removing the row it names
    /// leaves it a perfectly good resume point, and a peer that just proved it
    /// holds this mail is the last peer that needs it re-offered. The one
    /// thing a removal must never do is *shorten* what gets offered elsewhere,
    /// and it does not: cursors are per logical peer.
    ///
    /// Returns the number of carried envelopes removed, for caller logging.
    pub fn core_confirm_carried_deliveries(
        &self,
        peer_user_id: Vec<u8>,
        peer_known_msg_ids: Vec<Vec<u8>>,
        peer_authenticated: bool,
        now_ms: i64,
    ) -> Result<u64, CoreError> {
        // CARRY-02: durable removal requires an authenticated peer. An
        // unauthenticated confirm may only suppress re-offering for this
        // encounter (the spray plan's known-set exclusion), never remove.
        if !peer_authenticated {
            return Ok(0);
        }
        // §9.4, in the same shape and for the same reason: retiring a carried
        // envelope is the carry queue's ack, and a device still being adopted
        // retires nothing. ACK-MD-3 is untouched — this only ever removes
        // fewer rows, never more.
        if !self.link_gate_allows(crate::device_link::activation::CoreLinkGatedAction::Ack)? {
            return Ok(0);
        }
        if peer_known_msg_ids.is_empty() {
            return Ok(0);
        }
        let peer_hints: Vec<Vec<u8>> = (0..=CARRY_HINT_DAY_WINDOW_DAYS)
            .map(|days_ago| {
                compute_recipient_hint(peer_user_id.clone(), now_ms - days_ago * MS_PER_DAY)
            })
            .collect();
        let candidates = self.carried_envelopes_for_hints(peer_hints, now_ms)?;
        if candidates.is_empty() {
            return Ok(0);
        }
        let known: HashSet<Vec<u8>> = peer_known_msg_ids.into_iter().collect();
        let mut removed = 0_u64;
        for candidate in candidates {
            if known.contains(&candidate.msg_id)
                && self.remove_carried_envelope(candidate.msg_id)?
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// The relay rows one queued 1:1 envelope should be uploaded as
    /// (`specs/multi-device-v1.md` §7) — the outbound half of the same rule
    /// [`Self::core_relay_ack_ids_with_consumed`] enforces on the way back in.
    ///
    /// Exactly one of two shapes, decided by what this device knows about the
    /// recipient's roster:
    ///
    /// - **A person with fewer than two known devices — today's row, byte for
    ///   byte.** One row carrying the envelope's own `msg_id` and its own
    ///   stored `recipient_hint`; nothing is recomputed, so a legacy contact
    ///   (and a contact whose roster simply has not reached us) receives an
    ///   upload indistinguishable from the one this code posted before §7
    ///   existed. This covers the entire fleet in the field.
    /// - **A person with two or more roster-known devices — one row per
    ///   device.** Each carries [`crate::device_fanout_msg_id`] of
    ///   `(envelope.msg_id, device_id)` and that device's own daily hint, so
    ///   each row has exactly one true consumer and ACK-MD-1 can let that
    ///   consumer delete it.
    ///
    /// **Why the boundary is two and not one.** A person cannot hold a second
    /// device until §9's linking ceremony exists (WP3, after this work
    /// package), so a roster naming two devices can only have been signed by a
    /// build that also fetches under §7's per-device namespaces. A roster
    /// naming *one* device, by contrast, may well come from a build that
    /// publishes rosters and still polls only its person hints — addressing it
    /// per-device would starve it. Keeping the single-device case
    /// person-addressed is also exactly what the receiving side already
    /// believes: [`MessageStore::own_fleet_hints`] treats a fleet of one as
    /// owning the person's hints outright, so sender and recipient agree about
    /// which row has one true consumer without ever having to negotiate.
    ///
    /// **That argument is a debt WP3 inherits.** "A roster naming two devices
    /// implies a build that fetches per-device" holds only for as long as the
    /// linking ceremony that publishes such a roster is the same ceremony that
    /// activates §7 fetching on the joining device. §9's two-phase activation
    /// must therefore keep the two together: a device may not appear in a
    /// published roster until it has imported the bootstrap and is fetching
    /// under its own namespace. Splitting them — publishing the roster first
    /// and activating later — would silently starve the new device for the
    /// length of the gap, and nothing in this function could tell.
    ///
    /// **Dormant in WP2.** The per-device branch below cannot be reached in
    /// the field yet: no production writer creates a fleet larger than one
    /// device (that is WP3's activation ceremony), and no contact publishes a
    /// two-device roster for the same reason. The rule is implemented and
    /// pinned here so that the day WP3 writes the first fleet, addressing and
    /// acks are already correct on both sides of the wire.
    ///
    /// `own_sibling_sealed` is §7's "the sender's own sibling devices get rows
    /// too": when supplied, one further row per sibling of THIS device,
    /// addressed to that sibling's namespace. It is a separate body and not the
    /// envelope's, deliberately — `envelope.sealed` is sealed to the recipient,
    /// and a sibling could no more open it than a stranger could. What belongs
    /// in it is §8's sync record, sealed to the person's own inbox key, which
    /// WP4 mints; until then every caller passes `None` and no sibling row is
    /// produced. Passing the recipient-sealed bytes here would put copies on
    /// the relay that no device can ever open, so callers must not.
    ///
    /// Pure with respect to the store: it reads the rosters and the fleet and
    /// writes nothing, so a failed upload can re-plan the identical row set
    /// next pass. Every id is deterministic, so those retries dedupe
    /// server-side on `msg_id` with no relay change (`relayd` scopes rows by
    /// `(family_token, msg_id, recipient_hint)`).
    ///
    /// **1:1 envelopes only, and refused rather than merely documented.** A
    /// group-addressed envelope carries the group id in `recipient_user_id` and
    /// fans out per MEMBER through [`core_group_fanout_rows`]; §11 leaves that
    /// untouched, and a member's new device gets the group's mail through that
    /// member's own self-sync rather than through an M×D fan-out here. Handed a
    /// group envelope, this function would find no roster for the group id and
    /// plan the single group-hinted row that predates group fan-out entirely —
    /// plausible looking, and a durability regression that would only show up
    /// as a member somewhere not receiving mail. So `recipient_user_id` is
    /// looked up in the imported groups and a match is a [`CoreError`]: a doc
    /// comment is not a guard, and this one costs a single indexed lookup on a
    /// path that already reads the roster tables.
    pub fn core_outbound_relay_rows(
        &self,
        envelope: OutboundEnvelope,
        own_user_id: Vec<u8>,
        own_sibling_sealed: Option<Vec<u8>>,
    ) -> Result<Vec<CoreGroupFanoutRow>, CoreError> {
        // §9.4, the same rule as the hint builders and for the same reason: a
        // relay upload is this device announcing itself to a server every
        // contact can see. The queue is untouched -- these rows are re-planned
        // identically the moment activation closes -- so the effect of the
        // window is a pause, not a loss.
        if !self.link_gate_allows(crate::device_link::activation::CoreLinkGatedAction::Advertise)? {
            return Ok(Vec::new());
        }
        if self
            .get_group(envelope.recipient_user_id.clone())?
            .is_some()
        {
            return Err(CoreError::Store(
                "core_outbound_relay_rows is for 1:1 envelopes only; a group-addressed envelope \
                 fans out per member through core_group_fanout_rows"
                    .to_string(),
            ));
        }
        let recipient_devices =
            self.contact_active_device_ids(envelope.recipient_user_id.clone())?;
        let mut rows = if recipient_devices.len() < 2 {
            vec![CoreGroupFanoutRow {
                msg_id: envelope.msg_id.clone(),
                hop_ttl: envelope.hop_ttl,
                expiry: envelope.expiry,
                // The stored hint, not a fresh one: this row must be the row
                // that would have been posted anyway.
                recipient_hint: envelope.recipient_hint.clone(),
                sealed: envelope.sealed.clone(),
            }]
        } else {
            core_device_fanout_rows(
                envelope.msg_id.clone(),
                envelope.recipient_user_id.clone(),
                recipient_devices,
                envelope.hop_ttl,
                envelope.expiry,
                envelope.sealed.clone(),
                envelope.timestamp,
            )
        };
        if let Some(sealed) = own_sibling_sealed {
            let fleet = self.own_device_fleet()?;
            let siblings = fleet
                .device_ids
                .into_iter()
                .filter(|device_id| Some(device_id) != fleet.own_device_id.as_ref())
                .collect();
            rows.extend(core_device_fanout_rows(
                envelope.msg_id,
                own_user_id,
                siblings,
                envelope.hop_ttl,
                envelope.expiry,
                sealed,
                envelope.timestamp,
            ));
        }
        Ok(rows)
    }

    /// Relay ack ids for one poll pass, folding the consumed-SEEN rule
    /// (DTN_TODOS.md §3.1) in on top of [`core_should_ack_inbound`]'s
    /// Consumed/Expired rule -- so a device that has already consumed an
    /// envelope over BLE/LAN stops re-downloading its relay copy on every
    /// 60s poll pass instead of waiting out the full expiry window.
    ///
    /// Per item:
    /// - [`CoreInboundDisposition::Consumed`]: ack (same as
    ///   [`core_relay_ack_ids`]). [`CoreInboundDisposition::Expired`] does
    ///   NOT ack (ACK-02): expiry is computed from the client clock and is no
    ///   proof this device consumed anything, so a skewed clock must not be
    ///   able to delete a shared row for everyone; `relayd` prunes truly-dead
    ///   rows by its own server clock instead.
    /// - [`CoreInboundDisposition::Carried`]: never ack -- the relay copy is
    ///   the durable fallback until the real recipient (or another proxy)
    ///   fetches it.
    /// - [`CoreInboundDisposition::Seen`]: gather two independent pieces of
    ///   store evidence and ack only if
    ///   [`core_consumed_seen_is_ackable_with_hidden`] says so:
    ///   [`Self::message_origin_by_msg_id`] (did we durably retain this exact
    ///   envelope as an accepted or quarantined 1:1 message from someone
    ///   else?) and, for the kinds
    ///   that leave no such row, [`Self::consumed_hidden_msg_id_recorded`]
    ///   together with an own-self-hint check on the fetched row's
    ///   `recipient_hint`. Neither route acks something we merely muled,
    ///   echoed back as our own outbound, or read one copy of out of a
    ///   shared-mailbox group envelope.
    ///
    /// The own-self-hint check is the multi-device rules' [`FleetHint::OwnDevice`]
    /// classification (it was [`core_is_own_fanout_hint`] back when a person
    /// was a device, and reduces to exactly that on an unlinked install). Either
    /// way it is the BACKWARD-only [`CARRY_HINT_DAY_WINDOW_DAYS`] window every
    /// other routing-time hint check uses -- deliberately NOT the
    /// forward-looking push-subscription variants
    /// ([`MessageStore::relay_self_push_hints`]). A forward day is safe for
    /// *subscribing* to a topic and wrong here: this is a claim about an
    /// envelope that already exists, and envelopes are only ever created with a
    /// backward-looking hint (`causal_order.rs`).
    ///
    /// Safety invariant, stated verbatim (DTN_TODOS.md §3.1): "never ack a
    /// relay copy unless THIS device was the envelope's sole true endpoint
    /// consumer; when in doubt, don't ack."
    ///
    /// **Legacy group-row rule** (`specs/group-relay-durability.md` §5.2,
    /// closing DTN_TODOS.md N1): an item whose `recipient_hint` matches one
    /// of this device's imported groups' recent-day hints names a legacy
    /// shared-mailbox row that EVERY member fetches -- so it is never acked
    /// (not even on `Consumed`: this device is only one of several endpoint
    /// consumers). Since ACK-02 there is no `Expired` escape from this rule
    /// either: expiry never acks, so a legacy row is only ever deleted by
    /// `relayd`'s server-clock prune, which is correct for every member at
    /// once. New-style group mail never trips this rule: per-member
    /// fan-out rows ([`core_group_fanout_rows`]) are addressed to a member's
    /// OWN hint, indistinguishable from 1:1 mail, and their `Consumed` ack
    /// is correct precisely because each row has exactly one reader. Legacy
    /// rows simply age out within their normal expiry; the rule is
    /// unconditional per the approved spec (§7.3, no escape hatch).
    ///
    /// **Multi-device rules** (`specs/multi-device-v1.md` §7). The group rule
    /// above says a row with more than one true consumer is never deleted by
    /// one of them; ACK-MD-1 and ACK-MD-2 are the same sentence one level
    /// down, where the several consumers are one person's own devices. Each
    /// item's `recipient_hint` is classified against this device's own fleet
    /// ([`MessageStore::own_fleet_hints`]) and:
    ///
    /// - [`FleetHint::OwnDevice`] — a row in this device's own per-device
    ///   namespace, which has exactly one true consumer. Judged by every rule
    ///   below exactly as a 1:1 row is today (ACK-MD-1: only on `Consumed`,
    ///   never on `Carried` or `Expired`).
    /// - [`FleetHint::PersonShared`] — the bare person hint, on a fleet that
    ///   holds more than one device. Never acked (ACK-MD-2): a legacy sender
    ///   uploads exactly ONE such row, so the first sibling to fetch it must
    ///   leave it for the others; the content spreads by self-sync (§8, WP4)
    ///   and the churn is bounded by the row's 7-day expiry and ends when the
    ///   sender upgrades. Unconditional, like the legacy group rule and for
    ///   the identical reason — there is no `Expired` escape from it either.
    /// - [`FleetHint::Sibling`] — a row in a sibling's namespace. Never acked
    ///   (ACK-MD-1). This is the refusal that cannot be left to the crypto: §6
    ///   makes the inbox key person-scoped, so a sibling's row genuinely opens
    ///   here and would otherwise be reported `Consumed` and deleted out from
    ///   under the device it was addressed to — the §1 starvation failure,
    ///   exactly.
    /// - [`FleetHint::Foreign`] — everything else, judged as today.
    ///
    /// A device that has never linked has no siblings and no own device id, so
    /// every one of its own rows classifies as [`FleetHint::OwnDevice`] and
    /// nothing classifies as the other two: its behaviour here is byte-identical
    /// to before this rule existed, which
    /// `a_single_device_identity_plans_exactly_todays_acks` pins.
    ///
    /// ACK-MD-3 needs no code here and gets none: carried copies are governed
    /// by `Carried` never being ackable (above) and by the carry queue's
    /// digest-proof rule (`core_confirm_carried_deliveries`), neither of which
    /// this change touches. A person-sealed carried copy is still removed only
    /// on proof of receipt, never on dispatch.
    pub fn core_relay_ack_ids_with_consumed(
        &self,
        items: Vec<CoreRelayEnvelopeDisposition>,
        own_user_id: Vec<u8>,
        now_ms: i64,
    ) -> Result<Vec<i64>, CoreError> {
        // §9.4: a device that has not finished being adopted acks nothing at
        // all. Emptiness rather than an error, because an ack plan naming no
        // rows is an answer every caller already handles — and because
        // subtracting from an ack list can never make a deletion unsafe, only
        // decline one.
        if !self.link_gate_allows(crate::device_link::activation::CoreLinkGatedAction::Ack)? {
            return Ok(Vec::new());
        }
        // Recent-day hints of every imported group = the fingerprint of a
        // legacy shared-mailbox group row. Same day window the carry/confirm
        // paths use, so any row a member could still fetch is covered.
        let mut legacy_group_hints: HashSet<Vec<u8>> = HashSet::new();
        for group in self.list_groups()? {
            for days_ago in 0..=CARRY_HINT_DAY_WINDOW_DAYS {
                legacy_group_hints.insert(compute_recipient_hint(
                    group.id.clone(),
                    now_ms - days_ago * MS_PER_DAY,
                ));
            }
        }
        // §7's per-device namespaces, resolved once for the whole pass. Empty
        // of siblings and of a shared set on every install that has not
        // linked, which is what makes the classification below a no-op there.
        let fleet_hints = self.own_fleet_hints(&own_user_id, now_ms)?;
        let mut acked = Vec::with_capacity(items.len());
        for item in items {
            if legacy_group_hints.contains(&item.recipient_hint) {
                // Shared legacy row; other members still need it. Never ack.
                // (Expired needs no exception here: since ACK-02, expiry alone
                // never acks anything, so a legacy row's expiry cannot delete
                // the shared copy the other members are still fetching either
                // -- `relayd` prunes it server-side when it is truly dead.)
                continue;
            }
            let fleet_hint = fleet_hints.classify(&item.recipient_hint);
            if matches!(fleet_hint, FleetHint::PersonShared | FleetHint::Sibling) {
                // ACK-MD-2 (the person's one shared row, left for the
                // siblings) and ACK-MD-1 (a sibling's row is not ours to
                // delete). Both are unconditional in the disposition for the
                // same reason the legacy group row above is: this device is
                // not the sole true consumer, so nothing it observed about the
                // row -- consuming it, or calling it expired -- makes deleting
                // it safe for the device it was addressed to.
                continue;
            }
            if core_should_ack_inbound(item.disposition) {
                acked.push(item.relay_id);
                continue;
            }
            if item.disposition == CoreInboundDisposition::Seen {
                let origin = self.message_origin_by_msg_id(item.msg_id.clone())?;
                // Only pay for the hidden-kind lookups when the cheap
                // `messages`-row route has nothing to say (the common case
                // for chat mail is `Some(..)`, which short-circuits).
                //
                // ACK-MD-1 supplies the own-hint half now: on a linked device
                // the hidden-kind row has to be in this device's OWN namespace,
                // which is what `core_is_own_fanout_hint`'s person-wide check
                // meant back when a person was a device. Unlinked, the two are
                // the same set of hints over the same backward-only window.
                //
                // `core_record_consumed_hidden_msg_id` grants the licence
                // through this same `FleetHints` classification, so the write
                // side and the read side name one namespace and cannot drift
                // into disagreeing about which rows a marker vouches for.
                let (recorded_hidden, hint_is_own) = if origin.is_none() {
                    (
                        self.consumed_hidden_msg_id_recorded(item.msg_id, now_ms)?,
                        fleet_hint == FleetHint::OwnDevice,
                    )
                } else {
                    (false, false)
                };
                if core_consumed_seen_is_ackable_with_hidden(
                    origin,
                    own_user_id.clone(),
                    recorded_hidden,
                    hint_is_own,
                ) {
                    acked.push(item.relay_id);
                }
            }
        }
        Ok(acked)
    }

    /// Record that this device consumed `msg_id` as the envelope's SOLE true
    /// endpoint consumer, for a kind that leaves no `messages` row to prove
    /// it with -- the growth half of the relay-mailbox problem that
    /// [`Self::core_relay_ack_ids_with_consumed`] then acts on.
    ///
    /// **Safety invariant this function exists to enforce, stated verbatim
    /// (DTN_TODOS.md §3.1): never ack a relay copy unless THIS device was the
    /// envelope's sole true endpoint consumer; when in doubt, don't ack.**
    /// Every row written here is a standing licence to DELETE a relay copy
    /// later, so a row must only be written when all of the following hold,
    /// and the function refuses (returns `false`, writes nothing) otherwise:
    ///
    /// 1. **The caller proved consumption.** Call this ONLY from the point
    ///    where an envelope was opened with [`crate::open_message`] against
    ///    this device's own identity key -- pairwise-sealed to us, so we are
    ///    the only party who can open it -- AND the delivery path ran to
    ///    completion. A deliberate discard by that path (blocked sender,
    ///    unauthorized kind, unhandled kind) counts as consumption for the
    ///    same reason it counts as `Consumed`: we were the endpoint and the
    ///    envelope is finished with. A group-key open, a mule/carry, a failed
    ///    open, or a delivery that threw must never reach this call.
    ///    This one condition cannot be re-checked here -- it is the caller's
    ///    contract, and it is why both shells call this from exactly one
    ///    place each.
    /// 2. **The kind leaves no `messages` row**
    ///    ([`crate::core_kind_persists_msg_id_row`]). Chat kinds already have
    ///    durable evidence; duplicating it here would only grow the table.
    /// 3. **The `recipient_hint` is in THIS device's own namespace**, over
    ///    the backward-only [`CARRY_HINT_DAY_WINDOW_DAYS`] window — the same
    ///    [`FleetHint::OwnDevice`] classification
    ///    ([`MessageStore::own_fleet_hints`]) that
    ///    [`Self::core_relay_ack_ids_with_consumed`] reads at ack time, so the
    ///    write side of the licence and the read side of it name one namespace
    ///    and cannot drift apart. (It was [`core_is_own_fanout_hint`]'s
    ///    person-wide check back when a person was a device, and reduces to
    ///    exactly that on an unlinked install.) This is the belt to condition
    ///    1's braces: a pairwise open already implies the envelope was sealed
    ///    to us, and this additionally refuses anything whose *addressing* says
    ///    it might be for someone else — a sibling's namespace, or the person's
    ///    one shared row that ACK-MD-2 leaves for the whole fleet.
    /// 4. **The `recipient_hint` is not a group's shared hint.** A group hint
    ///    names a row every member fetches, so it is never ackable by anyone
    ///    -- checked here as well as at ack time, since a hint collision
    ///    between our own id and a group's is unlikely but not impossible.
    /// 5. **The envelope has not already expired**, and its recorded expiry
    ///    is clamped to [`MAX_CARRY_FUTURE_MS`] -- the same 30-day ceiling
    ///    relayd clamps posts to. This is what bounds the table: a row cannot
    ///    outlive the relay copy it vouches for.
    ///
    /// Recording is required on BOTH consumption paths -- mesh inbound
    /// (BLE/LAN) and relay-fetch inbound -- and both shells get that for free
    /// by calling from their single shared inbound-envelope processor: a
    /// relay-consumed hidden kind is then equally re-ackable if the same row
    /// is presented again (a cursor reset, or the periodic full sweep).
    ///
    /// Returns `true` if the set now vouches for `msg_id`. Callers should
    /// treat a `false` or an error as ordinary: failing to record costs a
    /// relay re-fetch, which is exactly the cost this whole mechanism trades
    /// against, and never costs a message.
    pub fn core_record_consumed_hidden_msg_id(
        &self,
        msg_id: Vec<u8>,
        kind: u8,
        recipient_hint: Vec<u8>,
        expiry_ms: i64,
        own_user_id: Vec<u8>,
        now_ms: i64,
    ) -> Result<bool, CoreError> {
        if msg_id.is_empty() || recipient_hint.is_empty() || own_user_id.is_empty() {
            return Ok(false);
        }
        if crate::protocol::core_kind_persists_msg_id_row(kind) {
            return Ok(false);
        }
        if expiry_ms <= now_ms {
            return Ok(false);
        }
        if self
            .own_fleet_hints(&own_user_id, now_ms)?
            .classify(&recipient_hint)
            != FleetHint::OwnDevice
        {
            return Ok(false);
        }
        if !self
            .groups_matching_hint(recipient_hint, now_ms)?
            .is_empty()
        {
            return Ok(false);
        }
        let expiry = expiry_ms.min(now_ms.saturating_add(MAX_CARRY_FUTURE_MS));
        self.insert_consumed_hidden_msg_id(msg_id, expiry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbound(id: u8, recipient: u8, expiry: i64, size: usize) -> OutboundEnvelope {
        OutboundEnvelope {
            msg_id: vec![id; 16],
            recipient_user_id: vec![recipient; 16],
            chat_id: vec![recipient; 16],
            sender_user_id: vec![1; 16],
            kind: 1,
            lamport: id as u64,
            timestamp: 1,
            hop_ttl: 7,
            expiry,
            recipient_hint: vec![recipient; 8],
            sealed: vec![0; size],
        }
    }

    fn receipt(id: u8, recipient: u8, expiry: i64, size: usize) -> OutgoingReceiptEnvelope {
        OutgoingReceiptEnvelope {
            msg_id: vec![id; 16],
            recipient_user_id: vec![recipient; 16],
            chat_id: vec![recipient; 16],
            sender_user_id: vec![1; 16],
            receipt_type: 1,
            through_lamport: id as u64,
            timestamp: 1,
            hop_ttl: 7,
            expiry,
            recipient_hint: vec![recipient; 8],
            sealed: vec![0; size],
        }
    }

    /// Test-only shorthand: a disposition item with a neutral (non-group)
    /// `recipient_hint`, for cases where the hint doesn't matter.
    fn disp(
        relay_id: i64,
        msg_id: Vec<u8>,
        disposition: CoreInboundDisposition,
    ) -> CoreRelayEnvelopeDisposition {
        CoreRelayEnvelopeDisposition {
            relay_id,
            msg_id,
            disposition,
            recipient_hint: vec![0xAA; 8],
        }
    }

    #[test]
    fn relay_acknowledgement_never_deletes_carried_or_seen_mail() {
        let items = vec![
            disp(1, vec![1; 16], CoreInboundDisposition::Consumed),
            disp(2, vec![2; 16], CoreInboundDisposition::Carried),
            disp(3, vec![3; 16], CoreInboundDisposition::Expired),
            disp(4, vec![4; 16], CoreInboundDisposition::Seen),
            disp(5, vec![5; 16], CoreInboundDisposition::Rejected),
        ];
        // Only the durably-consumed row acks. Expired (id 3) is deliberately
        // excluded (ACK-02): it is derived from the client clock and proves no
        // consumption, so a skewed clock must not delete shared mail. relayd
        // prunes truly-expired rows on its own server clock.
        assert_eq!(core_relay_ack_ids(items), vec![1]);
    }

    #[test]
    fn a_client_clock_expiry_never_authorizes_an_ack() {
        // ACK-02 owner: the `Expired` disposition comes purely from the client
        // clock and carries no proof of consumption, so it must never make a
        // relay row ackable. Only durable consumption may.
        assert!(!core_should_ack_inbound(CoreInboundDisposition::Expired));
        assert!(core_should_ack_inbound(CoreInboundDisposition::Consumed));
        let acked = core_relay_ack_ids(vec![
            disp(1, vec![1; 16], CoreInboundDisposition::Expired),
            disp(2, vec![2; 16], CoreInboundDisposition::Consumed),
        ]);
        assert_eq!(acked, vec![2], "expiry alone must not authorize a delete");
    }

    #[test]
    fn failed_delivery_is_never_acked() {
        // T4-06: a message that was ours but could not be durably stored must
        // leave the relay copy intact so the next poll re-fetches and retries.
        assert!(!core_should_ack_inbound(CoreInboundDisposition::Failed));
        let items = vec![
            disp(1, vec![1; 16], CoreInboundDisposition::Consumed),
            disp(2, vec![2; 16], CoreInboundDisposition::Failed),
        ];
        assert_eq!(core_relay_ack_ids(items), vec![1]);
    }

    // -- consumed-SEEN relay ack rule (DTN_TODOS.md §3.1 / D1) --------------

    #[test]
    fn consumed_seen_is_ackable_for_a_one_to_one_row_from_someone_else() {
        // Local storage convention: a 1:1 incoming row is keyed by the other
        // party, so chat_id == sender_user_id.
        let their_user_id = vec![1_u8; 16];
        let our_user_id = vec![9_u8; 16];
        let one_to_one_row = MessageOrigin {
            chat_id: their_user_id.clone(),
            sender_user_id: their_user_id,
        };
        assert!(core_consumed_seen_is_ackable(
            Some(one_to_one_row),
            our_user_id
        ));
    }

    #[test]
    fn consumed_seen_is_not_ackable_with_no_matching_store_row() {
        // No row means either "never consumed here" (just muled) or a
        // hidden kind (receipt, profile sync, ...) that leaves no durable
        // msg_id trace -- both must be left un-acked per the safety
        // invariant.
        let our_user_id = vec![9_u8; 16];
        assert!(!core_consumed_seen_is_ackable(None, our_user_id));
    }

    #[test]
    fn consumed_seen_is_never_ackable_for_a_group_row() {
        // A group row has chat_id = group.id, sender_user_id = another
        // member. The family shares one relay mailbox per family token, so
        // this relay copy is also every OTHER member's copy -- including a
        // member with internet-only connectivity and no BLE path. Acking it
        // would delete their message permanently: for group envelopes this
        // device is only one of several endpoint consumers, never "the"
        // consumer.
        let group_id = vec![7_u8; 16];
        let member_user_id = vec![1_u8; 16];
        let our_user_id = vec![9_u8; 16];
        let group_row = MessageOrigin {
            chat_id: group_id,
            sender_user_id: member_user_id,
        };
        assert!(!core_consumed_seen_is_ackable(Some(group_row), our_user_id));
    }

    #[test]
    fn consumed_seen_is_never_ackable_for_our_own_authored_row() {
        // Our own outbound message echoing back through relay proxy-polling
        // has a messages row too (sender_user_id == us), but that relay
        // copy exists for the recipient -- acking it would delete their
        // only remaining copy. In a 1:1 chat our authored row has chat_id =
        // the peer (so chat_id != sender already fails), but the
        // own-sender guard must hold on its own and not depend on that.
        let our_user_id = vec![9_u8; 16];
        let peer_user_id = vec![1_u8; 16];
        let own_outgoing_row = MessageOrigin {
            chat_id: peer_user_id,
            sender_user_id: our_user_id.clone(),
        };
        assert!(!core_consumed_seen_is_ackable(
            Some(own_outgoing_row),
            our_user_id.clone()
        ));
        // Degenerate shape with chat_id == sender_user_id == us: still
        // excluded purely by the own-sender guard.
        let own_keyed_row = MessageOrigin {
            chat_id: our_user_id.clone(),
            sender_user_id: our_user_id.clone(),
        };
        assert!(!core_consumed_seen_is_ackable(
            Some(own_keyed_row),
            our_user_id
        ));
    }

    #[test]
    fn consumed_seen_is_ackable_uses_content_equality() {
        // chat_id and sender_user_id are equal by content but distinct
        // Vec<u8> allocations, exactly as two separate SQLite column reads
        // produce.
        let their_user_id = vec![1_u8, 2, 3];
        let our_user_id = vec![9_u8, 9, 9];
        let row = MessageOrigin {
            chat_id: vec![1_u8, 2, 3],
            sender_user_id: their_user_id,
        };
        assert!(core_consumed_seen_is_ackable(Some(row), our_user_id));
    }

    #[test]
    fn relay_ack_ids_with_consumed_acks_a_ble_consumed_one_to_one_seen_copy_but_not_a_group_seen_copy(
    ) {
        // Integration test against the real store: a 1:1 envelope this
        // device already consumed over BLE (so it has a `messages` row) but
        // that the relay poll re-fetched (so its disposition is SEEN,
        // deduped before re-processing) should now be acked. A group
        // envelope with the same shape of "already consumed, now SEEN on
        // relay" must NOT be acked -- other family members still need the
        // shared-mailbox copy.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let own_user_id = vec![9_u8; 16];
        let their_user_id = vec![1_u8; 16];
        let group_id = vec![7_u8; 16];

        let one_to_one_msg_id = vec![21_u8; 16];
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: their_user_id.clone(),
                    sender_user_id: their_user_id,
                    lamport: 1,
                    timestamp: 1,
                    kind: 1,
                    payload: b"hi".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                one_to_one_msg_id.clone(),
                None,
            )
            .unwrap();

        let group_msg_id = vec![22_u8; 16];
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: group_id,
                    sender_user_id: vec![2_u8; 16],
                    lamport: 1,
                    timestamp: 1,
                    kind: 1,
                    payload: b"hi group".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                group_msg_id.clone(),
                None,
            )
            .unwrap();

        let unknown_msg_id = vec![23_u8; 16];

        // A different authenticated branch consumed over BLE is retained in
        // quarantine rather than rendered. That durable evidence is just as
        // strong for a sole-recipient 1:1 relay copy: leaving it unacked would
        // re-fetch the same conflict on every mailbox walk.
        store
            .insert_message(crate::StoredMessage {
                chat_id: vec![3_u8; 16],
                sender_user_id: vec![3_u8; 16],
                lamport: 8,
                timestamp: 1,
                kind: 1,
                payload: b"visible branch".to_vec(),
                sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
            })
            .unwrap();
        let quarantined_msg_id = vec![26_u8; 16];
        assert_eq!(
            store
                .insert_incoming_message_classified(
                    crate::StoredMessage {
                        chat_id: vec![3_u8; 16],
                        sender_user_id: vec![3_u8; 16],
                        lamport: 8,
                        timestamp: 2,
                        kind: 1,
                        payload: b"conflicting branch".to_vec(),
                        sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                    },
                    quarantined_msg_id.clone(),
                    None,
                )
                .unwrap(),
            crate::IncomingMessageInsertOutcome::QuarantinedConflict
        );

        let items = vec![
            disp(100, one_to_one_msg_id, CoreInboundDisposition::Seen),
            disp(150, quarantined_msg_id, CoreInboundDisposition::Seen),
            disp(200, group_msg_id, CoreInboundDisposition::Seen),
            disp(300, unknown_msg_id, CoreInboundDisposition::Seen),
            disp(400, vec![24_u8; 16], CoreInboundDisposition::Carried),
            disp(500, vec![25_u8; 16], CoreInboundDisposition::Consumed),
        ];

        let acked = store
            .core_relay_ack_ids_with_consumed(items, own_user_id, 1_000)
            .unwrap();
        assert_eq!(acked, vec![100, 150, 500]);
    }

    // -- consumed hidden-kind relay ack rule --------------------------------

    const HIDDEN_NOW: i64 = 1_700_000_000_000;

    /// Store fixture for the hidden-kind tests: an empty store plus this
    /// device's own user id.
    fn hidden_store() -> (MessageStore, Vec<u8>) {
        (
            MessageStore::open(":memory:".to_string()).unwrap(),
            vec![0x09_u8; 16],
        )
    }

    fn own_hint_at(own: &[u8], days_ago: i64) -> Vec<u8> {
        compute_recipient_hint(own.to_vec(), HIDDEN_NOW - days_ago * MS_PER_DAY)
    }

    /// A relay-fetched SEEN row with an explicit `recipient_hint`.
    fn seen_at_hint(relay_id: i64, msg_id: Vec<u8>, hint: Vec<u8>) -> CoreRelayEnvelopeDisposition {
        CoreRelayEnvelopeDisposition {
            relay_id,
            msg_id,
            disposition: CoreInboundDisposition::Seen,
            recipient_hint: hint,
        }
    }

    #[test]
    fn consumed_seen_with_hidden_needs_both_the_record_and_an_own_hint() {
        let own = vec![0x09_u8; 16];
        // The full None-origin truth table: only "recorded AND own hint" acks.
        assert!(core_consumed_seen_is_ackable_with_hidden(
            None,
            own.clone(),
            true,
            true
        ));
        assert!(!core_consumed_seen_is_ackable_with_hidden(
            None,
            own.clone(),
            true,
            false
        ));
        assert!(!core_consumed_seen_is_ackable_with_hidden(
            None,
            own.clone(),
            false,
            true
        ));
        assert!(!core_consumed_seen_is_ackable_with_hidden(
            None,
            own.clone(),
            false,
            false
        ));
    }

    #[test]
    fn consumed_seen_with_hidden_defers_to_the_messages_row_whenever_one_exists() {
        let own = vec![0x09_u8; 16];
        let them = vec![0x01_u8; 16];
        // A 1:1 row is ackable on its own evidence, hidden flags irrelevant.
        let one_to_one = MessageOrigin {
            chat_id: them.clone(),
            sender_user_id: them,
        };
        assert!(core_consumed_seen_is_ackable_with_hidden(
            Some(one_to_one),
            own.clone(),
            false,
            false
        ));
        // A group row is NOT ackable, and the hidden evidence must not be
        // able to override that -- the un-acking answer always wins.
        let group_row = MessageOrigin {
            chat_id: vec![0x77_u8; 16],
            sender_user_id: vec![0x01_u8; 16],
        };
        assert!(!core_consumed_seen_is_ackable_with_hidden(
            Some(group_row),
            own.clone(),
            true,
            true
        ));
        // Our own outbound echo likewise stays un-ackable.
        let own_echo = MessageOrigin {
            chat_id: vec![0x01_u8; 16],
            sender_user_id: own.clone(),
        };
        assert!(!core_consumed_seen_is_ackable_with_hidden(
            Some(own_echo),
            own,
            true,
            true
        ));
    }

    #[test]
    fn recording_accepts_a_receipt_consumed_under_our_own_hint() {
        let (store, own) = hidden_store();
        let msg_id = vec![0x21_u8; 16];
        assert!(store
            .core_record_consumed_hidden_msg_id(
                msg_id.clone(),
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap());
        assert!(store
            .consumed_hidden_msg_id_recorded(msg_id.clone(), HIDDEN_NOW)
            .unwrap());
        // Idempotent: consuming a second copy of the same envelope is a no-op
        // that still leaves the set vouching for it.
        assert!(store
            .core_record_consumed_hidden_msg_id(
                msg_id,
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS,
                own,
                HIDDEN_NOW,
            )
            .unwrap());
        assert_eq!(store.consumed_hidden_msg_id_count().unwrap(), 1);
    }

    #[test]
    fn recording_accepts_an_own_hint_from_anywhere_in_the_backward_window() {
        let (store, own) = hidden_store();
        // An envelope authored a week ago and only now consumed still carries
        // its creation-day hint; the backward window must cover it.
        for days_ago in 0..=CARRY_HINT_DAY_WINDOW_DAYS {
            let msg_id = vec![days_ago as u8; 16];
            assert!(
                store
                    .core_record_consumed_hidden_msg_id(
                        msg_id,
                        KIND_RECEIPT,
                        own_hint_at(&own, days_ago),
                        HIDDEN_NOW + 60_000,
                        own.clone(),
                        HIDDEN_NOW,
                    )
                    .unwrap(),
                "day {days_ago} of the carry window must be recordable",
            );
        }
        // One day past the window is not one of our hints any more.
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                vec![0xFF; 16],
                KIND_RECEIPT,
                own_hint_at(&own, CARRY_HINT_DAY_WINDOW_DAYS + 1),
                HIDDEN_NOW + 60_000,
                own,
                HIDDEN_NOW,
            )
            .unwrap());
    }

    #[test]
    fn recording_refuses_a_group_hint_a_foreign_hint_a_chat_kind_and_a_dead_envelope() {
        let own = vec![0x09_u8; 16];
        let (store, group_id) = store_with_group(vec![own.clone(), vec![0x01; 16]]);
        let live_expiry = HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS;

        // A group's shared hint: that row is every member's, never ours alone.
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                vec![0x01; 16],
                KIND_RECEIPT,
                compute_recipient_hint(group_id, HIDDEN_NOW),
                live_expiry,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap());

        // A hint that isn't ours at all -- what a muled/proxy-fetched
        // envelope carries. We are not its endpoint; the real recipient
        // still needs the relay copy.
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                vec![0x02; 16],
                KIND_RECEIPT,
                compute_recipient_hint(vec![0x01_u8; 16], HIDDEN_NOW),
                live_expiry,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap());

        // Chat kinds already leave a `messages` row; recording them here
        // would only grow the table for no new evidence.
        for kind in [
            KIND_TEXT,
            KIND_ATTACHMENT_MANIFEST,
            KIND_REACTION,
            crate::KIND_GROUP_METADATA_UPDATE,
        ] {
            assert!(
                !store
                    .core_record_consumed_hidden_msg_id(
                        vec![kind; 16],
                        kind,
                        own_hint_at(&own, 0),
                        live_expiry,
                        own.clone(),
                        HIDDEN_NOW,
                    )
                    .unwrap(),
                "kind {kind} persists a messages row and must not be recorded",
            );
        }

        // Already expired: the relay copy is ackable on `Expired` alone, so
        // there is nothing for a record to prove.
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                vec![0x03; 16],
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap());

        // Degenerate inputs fail closed rather than writing a row that could
        // later license a delete.
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                Vec::new(),
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                live_expiry,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap());
        assert!(!store
            .core_record_consumed_hidden_msg_id(
                vec![0x04; 16],
                KIND_RECEIPT,
                Vec::new(),
                live_expiry,
                own,
                HIDDEN_NOW,
            )
            .unwrap());
        assert_eq!(store.consumed_hidden_msg_id_count().unwrap(), 0);
    }

    #[test]
    fn recording_clamps_the_stored_expiry_to_the_relay_retention_ceiling() {
        let (store, own) = hidden_store();
        let msg_id = vec![0x31_u8; 16];
        // An attacker-authored far-future expiry must not buy a permanent row.
        assert!(store
            .core_record_consumed_hidden_msg_id(
                msg_id.clone(),
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW + 10 * 365 * MS_PER_DAY,
                own,
                HIDDEN_NOW,
            )
            .unwrap());
        let ceiling = HIDDEN_NOW + MAX_CARRY_FUTURE_MS;
        assert!(store
            .consumed_hidden_msg_id_recorded(msg_id.clone(), ceiling - 1)
            .unwrap());
        assert!(!store
            .consumed_hidden_msg_id_recorded(msg_id, ceiling)
            .unwrap());
    }

    #[test]
    fn recorded_hidden_kinds_expire_and_are_pruned_with_the_envelope() {
        let (store, own) = hidden_store();
        let short = vec![0x41_u8; 16];
        let long = vec![0x42_u8; 16];
        store
            .core_record_consumed_hidden_msg_id(
                short.clone(),
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW + 1_000,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap();
        store
            .core_record_consumed_hidden_msg_id(
                long.clone(),
                KIND_PROFILE_SYNC,
                own_hint_at(&own, 0),
                HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS,
                own,
                HIDDEN_NOW,
            )
            .unwrap();

        // A row past its expiry reads as absent even before the prune runs:
        // the answer must not depend on prune timing.
        assert!(!store
            .consumed_hidden_msg_id_recorded(short.clone(), HIDDEN_NOW + 1_000)
            .unwrap());
        assert_eq!(store.consumed_hidden_msg_id_count().unwrap(), 2);

        assert_eq!(
            store
                .prune_expired_consumed_hidden_msg_ids(HIDDEN_NOW + 1_000)
                .unwrap(),
            1,
        );
        assert_eq!(store.consumed_hidden_msg_id_count().unwrap(), 1);
        assert!(store
            .consumed_hidden_msg_id_recorded(long, HIDDEN_NOW + 1_000)
            .unwrap());
        assert!(!store
            .consumed_hidden_msg_id_recorded(short, HIDDEN_NOW)
            .unwrap());
    }

    #[test]
    fn relay_ack_ids_with_consumed_acks_a_ble_consumed_receipt_but_not_an_unrecorded_one() {
        // The field symptom this whole mechanism exists for: a receipt (the
        // highest-volume kind) consumed over BLE first, whose relay copy then
        // dedupes as SEEN on the next mailbox walk. Before the consumed-set
        // it was unackable and sat there for the full 7-day expiry.
        let (store, own) = hidden_store();
        let consumed_receipt = vec![0x51_u8; 16];
        let never_seen_here = vec![0x52_u8; 16];
        store
            .core_record_consumed_hidden_msg_id(
                consumed_receipt.clone(),
                KIND_RECEIPT,
                own_hint_at(&own, 0),
                HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap();

        let items = vec![
            seen_at_hint(100, consumed_receipt.clone(), own_hint_at(&own, 0)),
            // Same shape, never recorded: this is what a copy we only muled
            // past looks like, and it must stay in the mailbox.
            seen_at_hint(200, never_seen_here, own_hint_at(&own, 0)),
            // Recorded, but the relay handed it back under a hint that is not
            // ours -- so this row is not the one we consumed. Never ack.
            seen_at_hint(
                300,
                consumed_receipt.clone(),
                compute_recipient_hint(vec![0x01_u8; 16], HIDDEN_NOW),
            ),
        ];
        let acked = store
            .core_relay_ack_ids_with_consumed(items, own.clone(), HIDDEN_NOW)
            .unwrap();
        assert_eq!(acked, vec![100]);

        // And once the envelope's expiry has passed, the evidence lapses with
        // it -- by then the row is ackable as Expired instead.
        let later = HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS + 1;
        let acked = store
            .core_relay_ack_ids_with_consumed(
                vec![seen_at_hint(100, consumed_receipt, own_hint_at(&own, 0))],
                own,
                later,
            )
            .unwrap();
        assert!(acked.is_empty());
    }

    #[test]
    fn a_recorded_hidden_kind_is_never_acked_under_a_group_hint() {
        // Belt-and-braces against the one way a recorded msg_id could still
        // name a row other members depend on: the relay hands the row back
        // under a group's shared hint. The legacy-group-row rule must win
        // over the consumed evidence.
        let own = vec![0x09_u8; 16];
        let (store, group_id) = store_with_group(vec![own.clone(), vec![0x01; 16]]);
        let msg_id = vec![0x61_u8; 16];
        store
            .core_record_consumed_hidden_msg_id(
                msg_id.clone(),
                KIND_GROUP_INVITE,
                own_hint_at(&own, 0),
                HIDDEN_NOW + crate::DEFAULT_EXPIRY_MS,
                own.clone(),
                HIDDEN_NOW,
            )
            .unwrap();
        let items = vec![seen_at_hint(
            700,
            msg_id,
            compute_recipient_hint(group_id, HIDDEN_NOW),
        )];
        assert!(store
            .core_relay_ack_ids_with_consumed(items, own, HIDDEN_NOW)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_messages_row_ack_path_is_unchanged_by_the_hidden_set() {
        // Regression guard for the pre-existing rule: a 1:1 chat message
        // consumed over BLE still acks with no hidden record at all, and a
        // group `messages` row still does not.
        let (store, own) = hidden_store();
        let them = vec![0x01_u8; 16];
        let one_to_one = vec![0x71_u8; 16];
        let group_row = vec![0x72_u8; 16];
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: them.clone(),
                    sender_user_id: them,
                    lamport: 1,
                    timestamp: 1,
                    kind: KIND_TEXT,
                    payload: b"hi".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                one_to_one.clone(),
                None,
            )
            .unwrap();
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: vec![0x77_u8; 16],
                    sender_user_id: vec![0x02_u8; 16],
                    lamport: 1,
                    timestamp: 1,
                    kind: KIND_TEXT,
                    payload: b"hi all".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                group_row.clone(),
                None,
            )
            .unwrap();
        assert_eq!(store.consumed_hidden_msg_id_count().unwrap(), 0);

        let items = vec![
            seen_at_hint(10, one_to_one, own_hint_at(&own, 0)),
            seen_at_hint(20, group_row, own_hint_at(&own, 0)),
        ];
        let acked = store
            .core_relay_ack_ids_with_consumed(items, own, HIDDEN_NOW)
            .unwrap();
        assert_eq!(acked, vec![10]);
    }

    // -- D6 group relay durability (specs/group-relay-durability.md) --------

    /// Store fixture with one imported group; returns (store, group_id).
    fn store_with_group(member_ids: Vec<Vec<u8>>) -> (MessageStore, Vec<u8>) {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let group_id = vec![0x77_u8; 16];
        store
            .upsert_group(crate::Group {
                id: group_id.clone(),
                name: "fam".to_string(),
                member_user_ids: member_ids,
                key: vec![0x55; 32],
                metadata_revision: 0,
                metadata_changed_by: Vec::new(),
            })
            .unwrap();
        (store, group_id)
    }

    #[test]
    fn legacy_group_hint_row_is_never_acked_even_when_consumed() {
        let own = vec![9_u8; 16];
        let (store, group_id) = store_with_group(vec![own.clone(), vec![1; 16]]);
        let now: i64 = 1_700_000_000_000;
        // A legacy shared-mailbox row: recipient_hint derived from the GROUP
        // id (any recent day -- use two days ago to exercise the window).
        let legacy_hint = compute_recipient_hint(group_id, now - 2 * MS_PER_DAY);
        let items = vec![
            CoreRelayEnvelopeDisposition {
                relay_id: 1,
                msg_id: vec![1; 16],
                disposition: CoreInboundDisposition::Consumed,
                recipient_hint: legacy_hint.clone(),
            },
            // Same hint but Expired. Since ACK-02, expiry alone never acks --
            // not even for a legacy row -- so this device does not delete the
            // shared copy the other members still fetch; relayd prunes it
            // server-side when it is truly dead.
            CoreRelayEnvelopeDisposition {
                relay_id: 2,
                msg_id: vec![2; 16],
                disposition: CoreInboundDisposition::Expired,
                recipient_hint: legacy_hint,
            },
        ];
        let acked = store
            .core_relay_ack_ids_with_consumed(items, own, now)
            .unwrap();
        assert!(
            acked.is_empty(),
            "neither a consumed legacy row nor an expired one may be acked, got {acked:?}"
        );
    }

    #[test]
    fn fanout_row_consumed_under_own_hint_is_still_acked() {
        let own = vec![9_u8; 16];
        let (store, _group_id) = store_with_group(vec![own.clone(), vec![1; 16]]);
        let now: i64 = 1_700_000_000_000;
        // A per-member fan-out row is addressed to the MEMBER's own hint --
        // indistinguishable from 1:1 mail, so Consumed acks normally.
        let own_hint = compute_recipient_hint(own.clone(), now);
        let items = vec![CoreRelayEnvelopeDisposition {
            relay_id: 1,
            msg_id: vec![1; 16],
            disposition: CoreInboundDisposition::Consumed,
            recipient_hint: own_hint,
        }];
        let acked = store
            .core_relay_ack_ids_with_consumed(items, own, now)
            .unwrap();
        assert_eq!(acked, vec![1]);
    }

    // -- ACK-MD-1/2: per-device relay namespaces (multi-device-v1.md §7) ----

    const MD_NOW: i64 = 1_700_000_000_000;
    const MD_PERSON: [u8; 16] = [0x5A; 16];
    const MD_OWN_DEVICE: [u8; 16] = [0xA1; 16];
    const MD_SIBLING_DEVICE: [u8; 16] = [0xB2; 16];

    /// A store whose own fleet is what §9's two-phase activation would have
    /// left behind: this device first, then its siblings.
    fn store_with_fleet(device_ids: &[[u8; 16]]) -> MessageStore {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        store
            .set_own_device_fleet(crate::OwnDeviceFleet {
                own_device_id: device_ids.first().map(|id| id.to_vec()),
                device_ids: device_ids.iter().map(|id| id.to_vec()).collect(),
                projected_from: crate::RosterVersion {
                    recovery_epoch: 0,
                    seq: 1,
                },
            })
            .unwrap();
        store
    }

    fn device_hint_at(device_id: &[u8; 16], days_ago: i64) -> Vec<u8> {
        compute_recipient_hint(
            crate::core_device_namespace_id(MD_PERSON.to_vec(), device_id.to_vec()),
            MD_NOW - days_ago * MS_PER_DAY,
        )
    }

    fn person_hint_at(days_ago: i64) -> Vec<u8> {
        compute_recipient_hint(MD_PERSON.to_vec(), MD_NOW - days_ago * MS_PER_DAY)
    }

    fn md_item(
        relay_id: i64,
        disposition: CoreInboundDisposition,
        recipient_hint: Vec<u8>,
    ) -> CoreRelayEnvelopeDisposition {
        CoreRelayEnvelopeDisposition {
            relay_id,
            msg_id: vec![relay_id as u8; 16],
            disposition,
            recipient_hint,
        }
    }

    /// One row from a contact, durably retained -- the evidence that makes a
    /// `Seen` row ackable at all, so a namespace refusal that only worked
    /// because the store was empty would fail these tests.
    fn retain_incoming(store: &MessageStore, relay_id: i64) {
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: vec![0x01_u8; 16],
                    sender_user_id: vec![0x01_u8; 16],
                    lamport: relay_id as u64,
                    timestamp: relay_id,
                    kind: KIND_TEXT,
                    payload: b"hi".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                vec![relay_id as u8; 16],
                None,
            )
            .unwrap();
    }

    fn md_plan(store: &MessageStore, items: Vec<CoreRelayEnvelopeDisposition>) -> Vec<i64> {
        store
            .core_relay_ack_ids_with_consumed(items, MD_PERSON.to_vec(), MD_NOW)
            .unwrap()
    }

    /// ACK-MD-1: the one namespace this device may delete from, and only on
    /// CONSUMED. The window edge is included because a hint is a day salt: a
    /// row uploaded a week ago is still this device's own row.
    #[test]
    fn a_row_in_this_devices_own_namespace_is_acked_when_consumed() {
        let store = store_with_fleet(&[MD_OWN_DEVICE, MD_SIBLING_DEVICE]);
        let items = vec![
            md_item(
                1,
                CoreInboundDisposition::Consumed,
                device_hint_at(&MD_OWN_DEVICE, 0),
            ),
            md_item(
                2,
                CoreInboundDisposition::Consumed,
                device_hint_at(&MD_OWN_DEVICE, CARRY_HINT_DAY_WINDOW_DAYS),
            ),
            md_item(
                3,
                CoreInboundDisposition::Carried,
                device_hint_at(&MD_OWN_DEVICE, 0),
            ),
            md_item(
                4,
                CoreInboundDisposition::Expired,
                device_hint_at(&MD_OWN_DEVICE, 0),
            ),
        ];
        assert_eq!(md_plan(&store, items), vec![1, 2]);
    }

    /// ACK-MD-1's refusal, which is the whole reason the rule is stated about
    /// namespaces rather than about seals: §6 makes the inbox key
    /// person-scoped, so a sibling's row really does open here and really is
    /// reported CONSUMED. Deleting it would be the §1 starvation failure.
    #[test]
    fn a_siblings_row_is_refused_by_namespace_even_when_consumed() {
        let store = store_with_fleet(&[MD_OWN_DEVICE, MD_SIBLING_DEVICE]);
        for relay_id in 1..=3 {
            retain_incoming(&store, relay_id);
        }
        let items = vec![
            md_item(
                1,
                CoreInboundDisposition::Consumed,
                device_hint_at(&MD_SIBLING_DEVICE, 0),
            ),
            // No Expired escape, exactly as for a legacy group row: a clock
            // this device controls must not delete another device's mail.
            md_item(
                2,
                CoreInboundDisposition::Expired,
                device_hint_at(&MD_SIBLING_DEVICE, 0),
            ),
            // Nor the consumed-SEEN route: the sibling's row is refused before
            // any store evidence is consulted.
            md_item(
                3,
                CoreInboundDisposition::Seen,
                device_hint_at(&MD_SIBLING_DEVICE, CARRY_HINT_DAY_WINDOW_DAYS),
            ),
        ];
        assert!(
            md_plan(&store, items).is_empty(),
            "a sibling device's rows are never this device's to delete"
        );
    }

    /// ACK-MD-2: a legacy sender uploads ONE person-addressed row for the
    /// whole fleet. The first sibling to fetch it must leave it; the content
    /// spreads by self-sync (§8) and the row ages out on its own.
    #[test]
    fn a_multi_device_fleet_never_acks_the_legacy_person_row() {
        let store = store_with_fleet(&[MD_OWN_DEVICE, MD_SIBLING_DEVICE]);
        for relay_id in 1..=3 {
            retain_incoming(&store, relay_id);
        }
        let items = vec![
            md_item(1, CoreInboundDisposition::Consumed, person_hint_at(0)),
            md_item(2, CoreInboundDisposition::Expired, person_hint_at(0)),
            md_item(
                3,
                CoreInboundDisposition::Seen,
                person_hint_at(CARRY_HINT_DAY_WINDOW_DAYS),
            ),
        ];
        assert!(
            md_plan(&store, items).is_empty(),
            "the person's one shared row is left for the siblings"
        );
        // And the discriminator: the identical rows in this device's OWN
        // namespace are still acked, so the refusal is about addressing and
        // not about having stopped acking.
        let own_items = vec![
            md_item(
                1,
                CoreInboundDisposition::Consumed,
                device_hint_at(&MD_OWN_DEVICE, 0),
            ),
            md_item(
                3,
                CoreInboundDisposition::Seen,
                device_hint_at(&MD_OWN_DEVICE, 0),
            ),
        ];
        assert_eq!(md_plan(&store, own_items), vec![1, 3]);
    }

    /// The compatibility pin: a device with no sibling plans exactly the acks
    /// it planned before §7 existed, whether or not it has ever been linked.
    /// Every legacy build in the field is the first case; a person who links
    /// and then removes their second device is the second.
    #[test]
    fn a_single_device_identity_plans_exactly_todays_acks() {
        let unlinked = MessageStore::open(":memory:".to_string()).unwrap();
        let linked_alone = store_with_fleet(&[MD_OWN_DEVICE]);
        for store in [&unlinked, &linked_alone] {
            for relay_id in [1_i64, 4] {
                retain_incoming(store, relay_id);
            }
            let items = vec![
                md_item(1, CoreInboundDisposition::Consumed, person_hint_at(0)),
                md_item(2, CoreInboundDisposition::Carried, person_hint_at(0)),
                md_item(3, CoreInboundDisposition::Expired, person_hint_at(0)),
                // The consumed-SEEN route, which reads the own-hint check the
                // fleet classification now supplies: a person-addressed row
                // with a retained message row acks.
                md_item(
                    4,
                    CoreInboundDisposition::Seen,
                    person_hint_at(CARRY_HINT_DAY_WINDOW_DAYS),
                ),
                // A contact's hint stays foreign, and Carried stays unackable.
                md_item(
                    5,
                    CoreInboundDisposition::Carried,
                    compute_recipient_hint(vec![0x01_u8; 16], MD_NOW),
                ),
            ];
            assert_eq!(md_plan(store, items), vec![1, 4]);
        }
    }

    // -- §7 outbound fan-out ------------------------------------------------

    /// A person this device knows, holding `count` linked devices, taught
    /// through the real roster path rather than by writing the table: a
    /// contact row whose `sign_pk` is the person root (§3), then a genesis
    /// roster that root signed. If any DL rule would reject the document, this
    /// fixture fails rather than quietly leaving the store device-less.
    fn contact_with_linked_devices(store: &MessageStore, count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
        let person = crate::generate_identity();
        let devices: Vec<crate::DeviceKeypair> = (0..count)
            .map(|_| crate::generate_device_keypair())
            .collect();
        store
            .upsert_contact(crate::Contact {
                user_id: person.user_id.clone(),
                name: "Roster fixture".to_string(),
                sign_pk: person.sign_pk.clone(),
                agree_pk: person.agree_pk.clone(),
                relay_url: None,
                relay_token: None,
                nickname: None,
            })
            .unwrap();
        if count > 0 {
            let certs = devices
                .iter()
                .enumerate()
                .map(|(index, device)| {
                    crate::core_sign_device_cert(
                        crate::DeviceCert {
                            person_id: person.user_id.clone(),
                            device_sign_pk: device.sign_pk.clone(),
                            device_agree_pk: device.agree_pk.clone(),
                            added_epoch: 0,
                            flags: if index == 0 {
                                crate::DEVICE_CERT_FLAG_ROSTER_SIGNING
                            } else {
                                0
                            },
                            signer_sign_pk: Vec::new(),
                            signature: Vec::new(),
                        },
                        person.sign_sk.clone(),
                    )
                    .unwrap()
                })
                .collect();
            let roster = crate::core_sign_roster(
                crate::Roster {
                    person_id: person.user_id.clone(),
                    recovery_epoch: 0,
                    seq: 0,
                    devices: certs,
                    tombstones: Vec::new(),
                    approving_device_id: devices[0].device_id.clone(),
                    inbox_key_generation: 0,
                    signer_sign_pk: Vec::new(),
                    signature: Vec::new(),
                },
                person.sign_sk.clone(),
            )
            .unwrap();
            assert_eq!(
                store.apply_contact_roster(roster).unwrap().outcome,
                crate::RosterUpdateOutcome::Accepted,
                "the fixture roster must actually land"
            );
        }
        (
            person.user_id,
            devices.into_iter().map(|device| device.device_id).collect(),
        )
    }

    fn outbound_to(recipient_user_id: &[u8]) -> OutboundEnvelope {
        OutboundEnvelope {
            msg_id: vec![0x77; 16],
            recipient_user_id: recipient_user_id.to_vec(),
            chat_id: recipient_user_id.to_vec(),
            sender_user_id: MD_PERSON.to_vec(),
            kind: KIND_TEXT,
            lamport: 4,
            timestamp: MD_NOW,
            hop_ttl: 7,
            expiry: MD_NOW + crate::DEFAULT_EXPIRY_MS,
            recipient_hint: compute_recipient_hint(recipient_user_id.to_vec(), MD_NOW),
            sealed: b"sealed to the recipient person".to_vec(),
        }
    }

    fn plan_rows(store: &MessageStore, envelope: &OutboundEnvelope) -> Vec<CoreGroupFanoutRow> {
        store
            .core_outbound_relay_rows(envelope.clone(), MD_PERSON.to_vec(), None)
            .unwrap()
    }

    /// The compatibility pin the whole outbound half rests on: a contact this
    /// device holds no roster for -- every contact in the field -- is uploaded
    /// as the one person-addressed row it was uploaded as before §7, with the
    /// envelope's own id and its own stored hint, nothing recomputed.
    #[test]
    fn a_contact_with_no_roster_is_uploaded_exactly_as_today() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let (person_id, _) = contact_with_linked_devices(&store, 0);
        let envelope = outbound_to(&person_id);
        assert_eq!(
            plan_rows(&store, &envelope),
            vec![CoreGroupFanoutRow {
                msg_id: envelope.msg_id.clone(),
                hop_ttl: envelope.hop_ttl,
                expiry: envelope.expiry,
                recipient_hint: envelope.recipient_hint.clone(),
                sealed: envelope.sealed.clone(),
            }]
        );
    }

    /// A person who publishes a roster naming ONE device is still addressed as
    /// a person. The build that signed that roster may predate §7's fetch --
    /// two devices cannot exist before §9's linking does -- so addressing it
    /// per-device could starve it, and there is nothing to gain: one device is
    /// the sole true consumer of the person row either way.
    #[test]
    fn a_single_device_contact_is_still_addressed_as_a_person() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let (person_id, device_ids) = contact_with_linked_devices(&store, 1);
        let envelope = outbound_to(&person_id);
        let rows = plan_rows(&store, &envelope);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].msg_id, envelope.msg_id);
        assert_eq!(rows[0].recipient_hint, envelope.recipient_hint);
        assert_ne!(
            rows[0].msg_id,
            crate::device_fanout_msg_id(envelope.msg_id.clone(), device_ids[0].clone()),
            "no device dimension appears anywhere in a single-device upload"
        );
    }

    /// §7: one row per recipient device, each findable and deletable by that
    /// device alone.
    #[test]
    fn a_multi_device_contact_gets_one_row_per_device() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let (person_id, device_ids) = contact_with_linked_devices(&store, 3);
        let envelope = outbound_to(&person_id);
        let rows = plan_rows(&store, &envelope);

        assert_eq!(rows.len(), 3);
        for (row, device_id) in rows.iter().zip(&device_ids) {
            assert_eq!(
                row.msg_id,
                crate::device_fanout_msg_id(envelope.msg_id.clone(), device_id.clone())
            );
            assert!(
                crate::recent_device_hints_for(person_id.clone(), device_id.clone(), MD_NOW)
                    .contains(&row.recipient_hint),
                "each row is addressed where that device actually polls"
            );
            // §6: the seal is to the person, so every row carries identical
            // bytes and only the addressing differs.
            assert_eq!(row.sealed, envelope.sealed);
            assert_eq!(
                (row.hop_ttl, row.expiry),
                (envelope.hop_ttl, envelope.expiry)
            );
        }
        assert!(
            rows.iter()
                .all(|row| row.recipient_hint != envelope.recipient_hint),
            "ACK-MD-2: no bare person row is uploaded beside them -- it would \
             be a row no device is allowed to delete"
        );
        let ids: HashSet<Vec<u8>> = rows.iter().map(|row| row.msg_id.clone()).collect();
        assert_eq!(ids.len(), 3, "each device's row is independently ackable");
    }

    /// §7's own-sibling rows. The addressing ships here; the body does not
    /// exist until §8's sync records do (WP4), so the rows appear only when a
    /// caller supplies bytes the siblings can actually open.
    #[test]
    fn own_sibling_rows_wait_for_a_body_a_sibling_can_open() {
        let store = store_with_fleet(&[MD_OWN_DEVICE, MD_SIBLING_DEVICE]);
        let (person_id, _) = contact_with_linked_devices(&store, 0);
        let envelope = outbound_to(&person_id);

        assert_eq!(
            plan_rows(&store, &envelope).len(),
            1,
            "no caller mints a sync body yet, so no sibling row is planned"
        );

        let sync_sealed = b"sealed to this person's own inbox key".to_vec();
        let rows = store
            .core_outbound_relay_rows(
                envelope.clone(),
                MD_PERSON.to_vec(),
                Some(sync_sealed.clone()),
            )
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].sealed, sync_sealed, "never the recipient's bytes");
        assert_eq!(
            rows[1].msg_id,
            crate::device_fanout_msg_id(envelope.msg_id.clone(), MD_SIBLING_DEVICE.to_vec())
        );
        assert!(crate::recent_device_hints_for(
            MD_PERSON.to_vec(),
            MD_SIBLING_DEVICE.to_vec(),
            MD_NOW
        )
        .contains(&rows[1].recipient_hint));
        assert!(
            !rows.iter().any(|row| row.msg_id
                == crate::device_fanout_msg_id(envelope.msg_id.clone(), MD_OWN_DEVICE.to_vec())),
            "this device does not post itself mail it already holds"
        );
    }

    /// A group-addressed envelope is REFUSED here, not quietly mis-planned.
    /// Handed one, this function would find no roster for the group id and
    /// plan the single group-hinted row that predates group fan-out — a
    /// durability regression whose only symptom is a member somewhere not
    /// receiving mail.
    #[test]
    fn a_group_addressed_envelope_is_refused_rather_than_mis_planned() {
        let (store, group_id) = store_with_group(vec![MD_PERSON.to_vec()]);
        let envelope = outbound_to(&group_id);
        assert!(
            store
                .core_outbound_relay_rows(envelope.clone(), MD_PERSON.to_vec(), None)
                .is_err(),
            "a group id in recipient_user_id must be refused"
        );
        // The discriminator: the identical envelope addressed to a person this
        // device holds no roster for still plans its one row, so the refusal is
        // about the group and not about the function having stopped working.
        let (person_id, _) = contact_with_linked_devices(&store, 0);
        let mut to_person = envelope;
        to_person.recipient_user_id = person_id;
        assert_eq!(plan_rows(&store, &to_person).len(), 1);
    }

    /// The relay cost of §7's fan-out, stated as arithmetic rather than as a
    /// hope: one message costs `fleet_size × sealed_len`, and the worst case
    /// this codebase permits has to fit the family budget it is spending.
    ///
    /// The numbers are asserted exactly. Widening `DEVICE_HARD_CAP`, raising
    /// relayd's per-envelope cap, or shrinking a family's quota or rate all
    /// land here first, with the multiplication in front of whoever does it.
    #[test]
    fn a_max_cap_fanout_fits_the_family_relay_budget() {
        let worst_case_message_bytes =
            crate::DEVICE_HARD_CAP as u64 * RELAY_MAX_ENVELOPE_SEALED_BYTES;
        assert_eq!(worst_case_message_bytes, 8 * 1024 * 1024);

        // And that really is what the planner emits: rows carry the sealed body
        // unchanged, one per device (§6 — the seal is to the person).
        let sealed = vec![0xEE_u8; 4096];
        let device_ids: Vec<Vec<u8>> = (0..crate::DEVICE_HARD_CAP)
            .map(|index| vec![index as u8 + 1; crate::DEVICE_ID_LEN])
            .collect();
        let rows = core_device_fanout_rows(
            vec![0x77; 16],
            MD_PERSON.to_vec(),
            device_ids,
            7,
            MD_NOW + crate::DEFAULT_EXPIRY_MS,
            sealed.clone(),
            MD_NOW,
        );
        let planned_bytes: u64 = rows.iter().map(|row| row.sealed.len() as u64).sum();
        assert_eq!(rows.len(), crate::DEVICE_HARD_CAP as usize);
        assert_eq!(planned_bytes, crate::DEVICE_HARD_CAP as u64 * 4096);

        // A family may HOLD 32 such worst-case messages at once...
        assert_eq!(RELAY_FAMILY_QUOTA_BYTES / worst_case_message_bytes, 32);
        // ...and may PUSH 8 of them per minute, so the rate limiter cannot be
        // tripped by a single sender's ordinary traffic even at the hard cap.
        assert_eq!(RELAY_RATE_BYTES_PER_MIN / worst_case_message_bytes, 8);
        // The storage quota is the binding constraint, not the rate: a family
        // that pushed flat out for four minutes would fill it.
        assert_eq!(
            RELAY_FAMILY_QUOTA_BYTES / RELAY_RATE_BYTES_PER_MIN,
            4,
            "if this inverts, the rate limiter has become the tighter of the two"
        );
    }

    /// ACK-MD-1 on the WRITE side (fix: one namespace, named once). The
    /// consumed-hidden licence is granted through the same classification the
    /// ack planner reads, so a device-namespaced hidden-kind row records its
    /// marker and a sibling's does not.
    #[test]
    fn a_device_namespaced_hidden_kind_records_its_consumed_marker() {
        let store = store_with_fleet(&[MD_OWN_DEVICE, MD_SIBLING_DEVICE]);
        let expiry = MD_NOW + 60_000;
        let record = |msg_id: u8, hint: Vec<u8>| {
            store
                .core_record_consumed_hidden_msg_id(
                    vec![msg_id; 16],
                    crate::KIND_RECEIPT,
                    hint,
                    expiry,
                    MD_PERSON.to_vec(),
                    MD_NOW,
                )
                .unwrap()
        };

        assert!(
            record(1, device_hint_at(&MD_OWN_DEVICE, 0)),
            "a row in this device's own namespace is the one shape that records"
        );
        assert!(
            store
                .consumed_hidden_msg_id_recorded(vec![1; 16], MD_NOW)
                .unwrap(),
            "and the marker is readable back by the ack planner"
        );
        assert!(
            !record(2, device_hint_at(&MD_SIBLING_DEVICE, 0)),
            "a sibling's namespace is not this device's to license a delete in"
        );
        assert!(
            !record(3, person_hint_at(0)),
            "nor is the person's one shared row, on a fleet of more than one"
        );

        // The compatibility half: unlinked, the person's hints ARE this
        // device's own namespace, so the licence is granted exactly as before.
        let unlinked = MessageStore::open(":memory:".to_string()).unwrap();
        assert!(unlinked
            .core_record_consumed_hidden_msg_id(
                vec![4; 16],
                crate::KIND_RECEIPT,
                person_hint_at(0),
                expiry,
                MD_PERSON.to_vec(),
                MD_NOW,
            )
            .unwrap());
    }

    #[test]
    fn core_is_own_fanout_hint_matches_only_own_recent_hints() {
        let own = vec![0x09_u8; 16];
        let other = vec![0x01_u8; 16];
        let now: i64 = 1_700_000_000_000;
        // Own hint from today and from the edge of the window both match.
        assert!(core_is_own_fanout_hint(
            compute_recipient_hint(own.clone(), now),
            own.clone(),
            now
        ));
        assert!(core_is_own_fanout_hint(
            compute_recipient_hint(own.clone(), now - CARRY_HINT_DAY_WINDOW_DAYS * MS_PER_DAY),
            own.clone(),
            now
        ));
        // Another user's hint (e.g. a group id's, or a contact's) never does.
        assert!(!core_is_own_fanout_hint(
            compute_recipient_hint(other, now),
            own,
            now
        ));
    }

    /// Spec §6 scenario (1), expressed against a lightweight in-memory
    /// mailbox instead of the BLE-graph mesh_sim (which has no relay model):
    /// the author fans a group message out per member; BLE-first member C
    /// acks only C's own row, so internet-only member B still fetches B's
    /// row afterward -- and a legacy shared row in the same mailbox survives
    /// everyone's Consumed reads.
    #[test]
    fn fanout_keeps_internet_only_members_row_alive_after_another_member_acks() {
        let author = vec![0x0A_u8; 16];
        let member_b = vec![0x0B_u8; 16]; // internet-only
        let member_c = vec![0x0C_u8; 16]; // BLE-first
        let members = vec![author.clone(), member_b.clone(), member_c.clone()];
        let now: i64 = 1_700_000_000_000;
        let original_msg_id = vec![0x33_u8; 16];

        // "Relay": (relay_id, row) pairs, delete-on-ack.
        let mut mailbox: Vec<(i64, CoreGroupFanoutRow)> =
            core_group_fanout_rows(original_msg_id, members, 7, now + 1000, vec![0xEE; 64], now)
                .into_iter()
                .enumerate()
                .map(|(i, row)| (i as i64, row))
                .collect();
        assert_eq!(mailbox.len(), 3, "one row per member incl. author (§7.2)");

        // C polls: C's own row comes back Consumed (its fan-out id was never
        // seen over BLE even though C already has the group message there --
        // spec §3d), and the engine acks it. B's row is untouched because C
        // fetches by C's hints only.
        let (store_c, _group) = store_with_group(vec![member_c.clone()]);
        let c_hint = compute_recipient_hint(member_c.clone(), now);
        let c_items: Vec<CoreRelayEnvelopeDisposition> = mailbox
            .iter()
            .filter(|(_, row)| row.recipient_hint == c_hint)
            .map(|(id, row)| CoreRelayEnvelopeDisposition {
                relay_id: *id,
                msg_id: row.msg_id.clone(),
                disposition: CoreInboundDisposition::Consumed,
                recipient_hint: row.recipient_hint.clone(),
            })
            .collect();
        assert_eq!(c_items.len(), 1);
        let c_acks = store_c
            .core_relay_ack_ids_with_consumed(c_items, member_c, now)
            .unwrap();
        assert_eq!(c_acks.len(), 1, "C acks its own fan-out row");
        mailbox.retain(|(id, _)| !c_acks.contains(id));

        // B polls later: B's row is still there and fetchable by B's hint.
        let b_hint = compute_recipient_hint(member_b, now);
        let b_rows: Vec<_> = mailbox
            .iter()
            .filter(|(_, row)| row.recipient_hint == b_hint)
            .collect();
        assert_eq!(
            b_rows.len(),
            1,
            "internet-only member's durable copy must survive C's ack"
        );
    }

    /// The receive leg §6's plan left unpinned (field-found 2026-07-24): a
    /// fan-out row is addressed to the MEMBER's own hint, so the shells'
    /// pre-fix gate (`groups_matching_hint` alone) finds zero group-open
    /// candidates and the copy is misfiled as foreign mule traffic instead
    /// of delivered. `group_open_candidates` must surface the member's
    /// groups so the sealed body opens with the group key.
    #[test]
    fn fanout_row_opens_via_group_open_candidates_on_the_member_device() {
        let author = crate::generate_identity();
        let member = crate::generate_identity();
        let group = crate::create_group(
            "fam".to_string(),
            vec![author.user_id.clone(), member.user_id.clone()],
        )
        .unwrap();
        let now: i64 = 1_700_000_000_000;

        let sealed =
            crate::seal_group_message(author.clone(), group.clone(), b"dinner at 6".to_vec())
                .unwrap();
        let rows = core_group_fanout_rows(
            vec![0x33; 16],
            group.member_user_ids.clone(),
            7,
            now + 1000,
            sealed,
            now,
        );
        let member_hint = compute_recipient_hint(member.user_id.clone(), now);
        let member_row = rows
            .iter()
            .find(|row| row.recipient_hint == member_hint)
            .expect("fan-out addresses every member");

        // Member device state: group imported via its invite, row fetched.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        store.upsert_group(group).unwrap();

        // The hint-only gate can never open a fan-out copy (the bug).
        assert!(store
            .groups_matching_hint(member_row.recipient_hint.clone(), now)
            .unwrap()
            .is_empty());

        let candidates = store
            .group_open_candidates(
                member_row.recipient_hint.clone(),
                member.user_id.clone(),
                now,
            )
            .unwrap();
        let opened = candidates
            .into_iter()
            .find_map(|g| crate::open_group_message(g, member_row.sealed.clone()).ok())
            .expect("fan-out copy must open with the member's group key");
        assert_eq!(opened.payload, b"dinner at 6".to_vec());
        assert_eq!(opened.sender_user_id, author.user_id);
    }

    #[test]
    fn fanout_rows_cover_every_member_including_self_deterministically() {
        let original = vec![0x33_u8; 16];
        let me = vec![0x01_u8; 16];
        let them = vec![0x02_u8; 16];
        let members = vec![me.clone(), them.clone()];
        let a = core_group_fanout_rows(
            original.clone(),
            members.clone(),
            7,
            100,
            vec![0xEE; 32],
            1_000,
        );
        let b = core_group_fanout_rows(original.clone(), members, 7, 100, vec![0xEE; 32], 1_000);
        assert_eq!(a, b, "row set must be deterministic across retries");
        assert_eq!(a.len(), 2, "one row per member, including self (spec §7.2)");
        assert_eq!(a[0].msg_id, fanout_msg_id(original.clone(), me.clone()));
        assert_eq!(a[1].msg_id, fanout_msg_id(original, them.clone()));
        assert_ne!(a[0].msg_id, a[1].msg_id);
        assert_eq!(a[0].recipient_hint, compute_recipient_hint(me, 1_000));
        assert_eq!(a[1].recipient_hint, compute_recipient_hint(them, 1_000));
        for row in &a {
            assert_eq!((row.hop_ttl, row.expiry), (7, 100));
            assert_eq!(row.sealed, vec![0xEE; 32]);
        }
    }

    #[test]
    fn inbound_gate_prioritizes_seen_then_expiry() {
        assert_eq!(
            core_inbound_gate(false, u8::MAX, i64::MAX, 10),
            CoreInboundGate::Seen
        );
        assert_eq!(
            core_inbound_gate(true, crate::DEFAULT_HOP_TTL, 10, 10),
            CoreInboundGate::Expired
        );
        assert_eq!(
            core_inbound_gate(true, crate::DEFAULT_HOP_TTL, 11, 10),
            CoreInboundGate::Dispatch
        );
    }

    #[test]
    fn inbound_gate_rejects_amplified_hop_and_expiry_fields() {
        assert_eq!(
            core_inbound_gate(true, crate::DEFAULT_HOP_TTL + 1, 11, 10),
            CoreInboundGate::Rejected
        );
        assert_eq!(
            core_inbound_gate(
                true,
                crate::DEFAULT_HOP_TTL,
                10 + MAX_CARRY_FUTURE_MS + 1,
                10,
            ),
            CoreInboundGate::Rejected
        );
        assert_eq!(
            core_inbound_gate(true, crate::DEFAULT_HOP_TTL, 10 + MAX_CARRY_FUTURE_MS, 10,),
            CoreInboundGate::Dispatch
        );
    }

    #[test]
    fn pairwise_sender_authorization_limits_unknown_senders_to_onboarding() {
        for kind in [
            KIND_TEXT,
            KIND_RECEIPT,
            KIND_GROUP_INVITE,
            KIND_PROFILE_SYNC,
            KIND_FRIEND_DIRECTORY,
            KIND_LAN_ENDPOINT_HINT,
            KIND_ATTACHMENT_MANIFEST,
            KIND_REACTION,
        ] {
            assert!(!core_pairwise_sender_authorized(kind, false, false));
            assert!(core_pairwise_sender_authorized(kind, true, false));
            assert!(core_pairwise_sender_authorized(kind, false, true));
        }
        assert!(core_pairwise_sender_authorized(
            KIND_FRIEND_REQUEST,
            false,
            false
        ));
        assert!(core_pairwise_sender_authorized(
            KIND_INTRODUCED_FRIEND_REQUEST,
            false,
            false
        ));
        assert!(!core_pairwise_sender_authorized(0xFF, true, true));
        assert!(!core_pairwise_sender_authorized(
            crate::KIND_GROUP_METADATA_UPDATE,
            true,
            false
        ));
        assert!(!core_pairwise_sender_authorized(
            crate::KIND_ATTACHMENT_CHUNK,
            true,
            false
        ));
    }

    #[test]
    fn outbound_spray_filters_known_and_stops_at_shared_budget() {
        let known = HashSet::from([vec![2; 16]]);
        let selected = select_own_outbound(
            vec![
                vec![outbound(1, 7, 100, 4), outbound(2, 7, 100, 4)],
                vec![outbound(3, 8, 100, 5), outbound(4, 8, 100, 1)],
            ],
            &known,
            10,
            8,
        );
        assert_eq!(
            selected
                .iter()
                .map(|item| item.msg_id[0])
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn receipt_spray_excludes_the_digest_peer_and_known_ids() {
        let known = HashSet::from([vec![3; 16]]);
        let selected = select_own_receipts(
            vec![
                receipt(1, 9, 100, 2),
                receipt(2, 8, 100, 2),
                receipt(3, 7, 100, 2),
                receipt(4, 7, 5, 2),
            ],
            &[9; 16],
            &known,
            10,
            10,
        );
        assert_eq!(
            selected
                .iter()
                .map(|item| item.msg_id[0])
                .collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn digest_spray_plan_bounds_outbound_fan_in_by_the_shared_budget_across_contacts() {
        // FC2: the digest spray plan must stop fetching further contacts'
        // pending backlog once the shared outbound budget for this exchange
        // is already spent by an earlier contact -- not fetch every
        // contact's ciphertext up front and truncate afterward. Contacts
        // are visited alphabetically (`list_contacts`'s `ORDER BY name`),
        // so Bob's own two-envelope backlog alone exhausting the budget
        // must mean Carol's single envelope is never even queried.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let own_user_id = vec![1_u8; 16];
        let peer_user_id = vec![9_u8; 16];
        let bob = vec![2_u8; 16];
        let carol = vec![3_u8; 16];
        let now_ms = 1_700_000_000_000_i64;

        for (user_id, name) in [(&bob, "Bob"), (&carol, "Carol")] {
            store
                .upsert_contact(crate::Contact {
                    user_id: user_id.clone(),
                    name: name.to_string(),
                    sign_pk: vec![0; 32],
                    agree_pk: vec![0; 32],
                    relay_url: None,
                    relay_token: None,
                    nickname: None,
                })
                .unwrap();
        }

        let queue = |chat_id: &[u8], lamport: u64, msg_id: u8, sealed_len: usize| {
            let message = crate::StoredMessage {
                chat_id: chat_id.to_vec(),
                sender_user_id: own_user_id.clone(),
                lamport,
                timestamp: now_ms,
                kind: 1,
                payload: b"hi".to_vec(),
                sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
            };
            let envelope = OutboundEnvelope {
                msg_id: vec![msg_id; 16],
                recipient_user_id: chat_id.to_vec(),
                chat_id: chat_id.to_vec(),
                sender_user_id: own_user_id.clone(),
                kind: 1,
                lamport,
                timestamp: now_ms,
                hop_ttl: 7,
                expiry: now_ms + 60_000,
                recipient_hint: b"hint".to_vec(),
                sealed: vec![0xAB; sealed_len],
            };
            store
                .insert_outgoing_message(message, envelope, now_ms)
                .unwrap();
        };

        // Bob: two pending envelopes, 10 bytes each.
        queue(&bob, 1, 1, 10);
        queue(&bob, 2, 2, 10);
        // Carol: one pending envelope. Bob's list alone should already
        // exhaust a 15-byte budget, so Carol must never be queried.
        queue(&carol, 1, 3, 10);

        let plan = store
            .core_digest_spray_plan(
                own_user_id,
                peer_user_id,
                vec![],
                vec![],
                now_ms,
                u64::MAX,
                15,
                0,
                0,
                crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                vec![],
                None,
            )
            .unwrap();

        assert_eq!(
            plan.own_outbound_frames.len(),
            1,
            "only Bob's first envelope fits the 15-byte budget"
        );
        assert_eq!(
            store.test_sealed_reads(),
            2,
            "Bob's two envelopes are decoded (one selected, one decoded \
             only to learn it overflows the budget); Carol's envelope must \
             never be fetched once the shared budget is already spent"
        );
    }

    #[test]
    fn digest_spray_plan_bounds_hidden_kinds_to_once_per_session_for_legacy_peers() {
        // Mixed-version resend chatter: a peer without CAP_ACKS_HIDDEN_KINDS
        // never advances its DELIVERED watermark past hidden kinds, so they
        // would re-select on every digest for 7 days. The plan must include
        // each hidden envelope once per link session toward such a peer
        // (reporting it in offered_hidden_msg_ids), keep visible kinds
        // unaffected, and leave capability peers entirely ungated.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let own_user_id = vec![1_u8; 16];
        let peer_user_id = vec![9_u8; 16];
        let bob = vec![2_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        store
            .upsert_contact(crate::Contact {
                user_id: bob.clone(),
                name: "Bob".to_string(),
                sign_pk: vec![0; 32],
                agree_pk: vec![0; 32],
                relay_url: None,
                relay_token: None,
                nickname: None,
            })
            .unwrap();

        let queue = |kind: u8, lamport: u64, msg_id: u8| {
            let message = crate::StoredMessage {
                chat_id: bob.clone(),
                sender_user_id: own_user_id.clone(),
                lamport,
                timestamp: now_ms,
                kind,
                payload: b"hi".to_vec(),
                sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
            };
            let envelope = OutboundEnvelope {
                msg_id: vec![msg_id; 16],
                recipient_user_id: bob.clone(),
                chat_id: bob.clone(),
                sender_user_id: own_user_id.clone(),
                kind,
                lamport,
                timestamp: now_ms,
                hop_ttl: 7,
                expiry: now_ms + 60_000,
                recipient_hint: b"hint".to_vec(),
                sealed: vec![0xAB; 10],
            };
            store
                .insert_outgoing_message(message, envelope, now_ms)
                .unwrap();
        };
        queue(crate::KIND_FRIEND_REQUEST, 1, 1);
        queue(crate::KIND_TEXT, 2, 2);

        let plan = |acks: Vec<u8>, offered: Vec<Vec<u8>>| {
            store
                .core_digest_spray_plan(
                    own_user_id.clone(),
                    peer_user_id.clone(),
                    vec![],
                    vec![],
                    now_ms,
                    u64::MAX,
                    1024 * 1024,
                    0,
                    0,
                    acks,
                    offered,
                    None,
                )
                .unwrap()
        };

        // Legacy peer, first digest of the session: everything goes out and
        // the hidden envelope is reported for the shell to record.
        let first = plan(vec![], vec![]);
        assert_eq!(first.own_outbound_frames.len(), 2);
        assert_eq!(first.offered_hidden_msg_ids, vec![vec![1_u8; 16]]);

        // Same session, next digest (e.g. the ~3-5 min re-digest): the
        // hidden envelope is suppressed, the visible one still re-sprays.
        let second = plan(vec![], first.offered_hidden_msg_ids.clone());
        assert_eq!(second.own_outbound_frames.len(), 1);
        assert!(second.offered_hidden_msg_ids.is_empty());

        // A peer that acks this exact kind: no gating, nothing to record.
        let capable = plan(vec![crate::KIND_FRIEND_REQUEST], vec![]);
        assert_eq!(capable.own_outbound_frames.len(), 2);
        assert!(capable.offered_hidden_msg_ids.is_empty());

        // Per kind, not per peer: a peer that acks every hidden kind *except*
        // this one is gated on this one alone, and its other kinds keep the
        // watermark. This is the deployed fleet's case for a gossiped roster,
        // and the reason the distinction is pinned here.
        let others: Vec<u8> = crate::HIDDEN_SPRAY_KINDS
            .into_iter()
            .filter(|kind| *kind != crate::KIND_FRIEND_REQUEST)
            .collect();
        let partial = plan(others, first.offered_hidden_msg_ids.clone());
        assert_eq!(partial.own_outbound_frames.len(), 1);
        assert!(partial.offered_hidden_msg_ids.is_empty());
    }

    // --- per-encounter foreign-carry budget --------------------------------

    /// The `msg_id` an envelope frame carries, read straight back out of the
    /// header (`encode_envelope_frame`: type byte, then the 16-byte id).
    fn frame_msg_id(frame: &[u8]) -> Vec<u8> {
        frame[1..17].to_vec()
    }

    /// Seed a carry queue with `count` foreign envelopes of `sealed_len`
    /// bytes each, received oldest-first in id order (`carried-000` first).
    fn seed_carried(store: &MessageStore, count: usize, sealed_len: usize, now_ms: i64) {
        for index in 0..count {
            let mut msg_id = vec![0_u8; 16];
            msg_id[0] = 0xC0;
            msg_id[1] = index as u8;
            store
                .enqueue_carried_envelope(
                    crate::CarriedEnvelope {
                        msg_id,
                        hop_ttl: 7,
                        expiry: now_ms + 600_000,
                        recipient_hint: vec![0xE0, index as u8],
                        sealed: vec![0xAB; sealed_len],
                    },
                    false,
                    // Distinct, increasing received_at so the oldest-first
                    // ordering under test is unambiguous.
                    now_ms - 100_000 + index as i64,
                    5 * 1024 * 1024,
                )
                .unwrap();
        }
    }

    #[test]
    fn carried_spray_stops_at_the_encounter_budget_oldest_first() {
        // A courier phone holding a big foreign backlog must offer only a
        // bounded slice of it per encounter, taken oldest first, and must
        // never emit a partial envelope to make the last few bytes fit.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let now_ms = 1_700_000_000_000_i64;
        seed_carried(&store, 5, 100, now_ms);

        // 250 bytes fits two 100-byte envelopes; the third would overflow.
        let plan = store
            .core_digest_spray_plan(
                vec![1_u8; 16],
                vec![9_u8; 16],
                vec![],
                vec![],
                now_ms,
                250,
                0,
                0,
                0,
                crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                vec![],
                None,
            )
            .unwrap();

        let ids: Vec<Vec<u8>> = plan
            .carried_frames
            .iter()
            .map(|f| frame_msg_id(f))
            .collect();
        assert_eq!(
            ids,
            vec![
                {
                    let mut id = vec![0_u8; 16];
                    id[0] = 0xC0;
                    id
                },
                {
                    let mut id = vec![0_u8; 16];
                    id[0] = 0xC0;
                    id[1] = 1;
                    id
                },
            ],
            "the two oldest carried envelopes, in received order"
        );
        for frame in &plan.carried_frames {
            assert_eq!(
                frame.len(),
                1 + 16 + 1 + 8 + 2 + 100,
                "every offered frame is whole -- the budget never truncates one"
            );
        }
    }

    #[test]
    fn the_plan_reports_the_set_it_advertises_and_what_it_costs() {
        // The identical-set suppression in `spray_policy` is only as honest as
        // this digest: it must change when the advertised set changes and must
        // not change when the same set is re-planned. `plan_bytes` must be the
        // sealed bytes actually offered, because that is what the per-link
        // burst allowance is charged.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let now_ms = 1_700_000_000_000_i64;
        seed_carried(&store, 3, 100, now_ms);

        let plan_for = |budget: u64| {
            store
                .core_digest_spray_plan(
                    vec![1_u8; 16],
                    vec![9_u8; 16],
                    vec![],
                    vec![],
                    now_ms,
                    budget,
                    0,
                    0,
                    0,
                    crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                    vec![],
                    None,
                )
                .unwrap()
        };

        let two = plan_for(250);
        assert_eq!(two.carried_frames.len(), 2);
        assert_eq!(two.plan_bytes, 200, "two 100-byte sealed payloads");
        assert_eq!(two.lanes.carried.bytes, 200);
        // Re-planning the same store gives the same answer, so a re-offer of
        // an unchanged set is recognisable as one.
        assert_eq!(plan_for(250).lanes.carried, two.lanes.carried);

        let three = plan_for(1_000);
        assert_eq!(three.carried_frames.len(), 3);
        assert_eq!(three.plan_bytes, 300);
        assert_ne!(
            three.lanes.carried.set_digest, two.lanes.carried.set_digest,
            "a wider set must not look identical to a narrower one"
        );
        // A lane that selected nothing must be reported as empty rather than
        // as an unchanging set: `admit_plan` neither suppresses nor charges an
        // empty lane, and must not remember it as already offered.
        assert_eq!(three.lanes.own_outbound.bytes, 0);
        assert_eq!(three.lanes.own_receipts.bytes, 0);

        let empty = plan_for(0);
        assert_eq!(empty.plan_bytes, 0);
        assert_eq!(empty.lanes.carried.bytes, 0);
        assert!(empty.carried_frames.is_empty());
    }

    #[test]
    fn zero_carried_budget_silences_the_foreign_lane_only() {
        // The fairness knob must be able to stand the foreign lane down
        // entirely without touching this device's own mail or receipts.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let own_user_id = vec![1_u8; 16];
        let bob = vec![2_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        seed_carried(&store, 3, 100, now_ms);
        store
            .upsert_contact(crate::Contact {
                user_id: bob.clone(),
                name: "Bob".to_string(),
                sign_pk: vec![0; 32],
                agree_pk: vec![0; 32],
                relay_url: None,
                relay_token: None,
                nickname: None,
            })
            .unwrap();
        store
            .insert_outgoing_message(
                crate::StoredMessage {
                    chat_id: bob.clone(),
                    sender_user_id: own_user_id.clone(),
                    lamport: 1,
                    timestamp: now_ms,
                    kind: 1,
                    payload: b"hi".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                OutboundEnvelope {
                    msg_id: vec![7_u8; 16],
                    recipient_user_id: bob.clone(),
                    chat_id: bob.clone(),
                    sender_user_id: own_user_id.clone(),
                    kind: 1,
                    lamport: 1,
                    timestamp: now_ms,
                    hop_ttl: 7,
                    expiry: now_ms + 60_000,
                    recipient_hint: b"hint".to_vec(),
                    sealed: vec![0xAB; 10],
                },
                now_ms,
            )
            .unwrap();

        let plan = store
            .core_digest_spray_plan(
                own_user_id,
                vec![9_u8; 16],
                vec![],
                vec![],
                now_ms,
                0,
                1024 * 1024,
                1024,
                128,
                crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                vec![],
                None,
            )
            .unwrap();

        assert!(plan.carried_frames.is_empty());
        assert_eq!(plan.own_outbound_frames.len(), 1);
    }

    #[test]
    fn carried_backlog_is_paced_across_re_digests_not_dropped() {
        // Nothing the budget excludes is lost: the next re-digest, with the
        // peer now advertising the first round's msg_ids as known, offers the
        // next tranche -- and the carry queue itself is untouched throughout
        // (removal still waits on digest-proof of receipt).
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let now_ms = 1_700_000_000_000_i64;
        seed_carried(&store, 6, 100, now_ms);

        let round = |known: Vec<Vec<u8>>| {
            store
                .core_digest_spray_plan(
                    vec![1_u8; 16],
                    vec![9_u8; 16],
                    vec![],
                    known,
                    now_ms,
                    200,
                    0,
                    0,
                    0,
                    crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                    vec![],
                    None,
                )
                .unwrap()
        };

        let first = round(vec![]);
        let first_ids: Vec<Vec<u8>> = first
            .carried_frames
            .iter()
            .map(|f| frame_msg_id(f))
            .collect();
        assert_eq!(first_ids.len(), 2);

        let second = round(first_ids.clone());
        let second_ids: Vec<Vec<u8>> = second
            .carried_frames
            .iter()
            .map(|f| frame_msg_id(f))
            .collect();
        assert_eq!(second_ids.len(), 2);
        assert!(
            second_ids.iter().all(|id| !first_ids.contains(id)),
            "the second round advances to the next tranche"
        );

        let third = round([first_ids, second_ids].concat());
        assert_eq!(third.carried_frames.len(), 2, "and the last two follow");

        // All six are still held: pacing changes what is offered, never what
        // is carried.
        assert_eq!(
            store
                .carried_envelopes_for_peer_sync(vec![], vec![], now_ms, u64::MAX, u32::MAX, None)
                .unwrap()
                .rows
                .len(),
            6
        );
    }

    #[test]
    fn carried_backlog_walks_forward_even_when_the_peers_digest_never_grows() {
        // The case the byte budget alone could not handle. A peer's digest
        // advertises a bounded, FIXED id set that never includes what it just
        // received -- a courier whose store is larger than that cap, or a peer
        // whose advertised list is already full of other traffic. Re-reading
        // from the oldest row every round then re-offers the same head
        // forever and the young tail is never reached at all. With the cursor
        // the same three rounds walk the whole backlog and then go quiet.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let now_ms = 1_700_000_000_000_i64;
        seed_carried(&store, 6, 100, now_ms);

        let round = |cursor: Option<CoreCarriedCursor>| {
            store
                .core_digest_spray_plan(
                    vec![1_u8; 16],
                    vec![9_u8; 16],
                    vec![],
                    // Fixed and unhelpful: nothing this peer says it holds
                    // overlaps our carry queue, on any round.
                    vec![vec![0xFF; 16]],
                    now_ms,
                    200,
                    0,
                    0,
                    0,
                    crate::protocol::HIDDEN_SPRAY_KINDS.to_vec(),
                    vec![],
                    cursor,
                )
                .unwrap()
        };

        let mut cursor = None;
        let mut offered: Vec<Vec<u8>> = Vec::new();
        for expected in [2_usize, 2, 2] {
            let plan = round(cursor.clone());
            assert_eq!(
                plan.carried_frames.len(),
                expected,
                "each round offers the next page, not the same head again"
            );
            offered.extend(plan.carried_frames.iter().map(|f| frame_msg_id(f)));
            cursor = plan.next_carried_cursor;
        }

        let mut unique = offered.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            6,
            "three rounds of two walk all six distinct envelopes -- no row is \
             offered twice and none is skipped"
        );

        let quiet = round(cursor);
        assert!(
            quiet.carried_frames.is_empty(),
            "the walk has reached the tail, so the lane falls silent"
        );
        assert!(quiet.carried_exhausted);

        // And the whole point: nothing was acked or deleted along the way.
        // Removal still waits on digest-proof of receipt.
        assert_eq!(
            store
                .carried_envelopes_for_peer_sync(vec![], vec![], now_ms, u64::MAX, u32::MAX, None)
                .unwrap()
                .rows
                .len(),
            6,
            "a full walk offers; it never drops a carried copy"
        );
    }

    #[test]
    fn hello_identity_is_locked_after_first_value() {
        assert!(core_hello_identity_matches(None, vec![1]));
        assert!(core_hello_identity_matches(Some(vec![1]), vec![1]));
        assert!(!core_hello_identity_matches(Some(vec![1]), vec![2]));
    }

    // -- D2 mule-drain-confirm (DTN_TODOS.md §3.2) ---------------------------

    const BIG_BUDGET: i64 = 5 * 1024 * 1024;

    fn carried_envelope(msg_id: &[u8], hint: Vec<u8>, expiry: i64) -> CarriedEnvelope {
        CarriedEnvelope {
            msg_id: msg_id.to_vec(),
            hop_ttl: 7,
            expiry,
            recipient_hint: hint,
            sealed: msg_id.to_vec(),
        }
    }

    #[test]
    fn digest_advertised_msg_ids_lists_carried_then_recent_consumed() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        store
            .enqueue_carried_envelope(
                carried_envelope(&[1; 16], b"hint".to_vec(), 9_000),
                false,
                1_000,
                BIG_BUDGET,
            )
            .unwrap();
        store
            .insert_incoming_message(
                crate::StoredMessage {
                    chat_id: vec![9; 16],
                    sender_user_id: vec![9; 16],
                    lamport: 1,
                    timestamp: 1,
                    kind: 1,
                    payload: b"hi".to_vec(),
                    sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                },
                vec![2; 16],
                None,
            )
            .unwrap();

        let ids = store.core_digest_advertised_msg_ids().unwrap();
        assert_eq!(ids, vec![vec![1; 16], vec![2; 16]]);
    }

    fn seq_msg_id(i: u64) -> Vec<u8> {
        let mut msg_id = vec![0_u8; 16];
        msg_id[0..8].copy_from_slice(&i.to_be_bytes());
        msg_id
    }

    fn seed_advertised_carried(store: &MessageStore, count: u64) {
        for i in 0..count {
            store
                .enqueue_carried_envelope(
                    carried_envelope(&seq_msg_id(i), b"hint".to_vec(), 9_000_000),
                    false,
                    1_000 + i as i64,
                    BIG_BUDGET,
                )
                .unwrap();
        }
    }

    fn seed_consumed(store: &MessageStore, count: u64) {
        for i in 0..count {
            let mut msg_id = vec![0xEE_u8; 16];
            msg_id[8..16].copy_from_slice(&i.to_be_bytes());
            store
                .insert_incoming_message(
                    crate::StoredMessage {
                        chat_id: vec![9; 16],
                        sender_user_id: vec![9; 16],
                        lamport: 1 + i,
                        timestamp: 1 + i as i64,
                        kind: 1,
                        payload: b"hi".to_vec(),
                        sender_device_id: crate::LEGACY_DEVICE_ID.to_vec(),
                    },
                    msg_id,
                    None,
                )
                .unwrap();
        }
    }

    #[test]
    fn digest_advertised_msg_ids_reserves_room_for_consumed_proof_under_a_heavy_carry() {
        // A courier-scale carry queue must not crowd out proof of receipt:
        // carried is capped at its share and every consumed id still lands.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        seed_advertised_carried(&store, 600);
        seed_consumed(&store, 50);

        let ids = store.core_digest_advertised_msg_ids().unwrap();
        assert_eq!(
            ids.len(),
            DIGEST_ADVERTISED_CARRIED_SHARE as usize + 50,
            "carried share plus every consumed id"
        );

        // The carried half is the NEWEST 256 (msg_ids 344..=599), not the
        // oldest window that eviction deletes first.
        let carried_part = &ids[..DIGEST_ADVERTISED_CARRIED_SHARE as usize];
        let expected_newest: Vec<Vec<u8>> = (600 - DIGEST_ADVERTISED_CARRIED_SHARE..600)
            .map(seq_msg_id)
            .collect();
        let mut got = carried_part.to_vec();
        got.sort();
        let mut want = expected_newest;
        want.sort();
        assert_eq!(got, want, "advertisement covers the newest carried rows");

        for i in 0..50_u64 {
            let mut msg_id = vec![0xEE_u8; 16];
            msg_id[8..16].copy_from_slice(&i.to_be_bytes());
            assert!(ids.contains(&msg_id), "consumed id {i} must be advertised");
        }
    }

    #[test]
    fn digest_advertised_msg_ids_lets_consumed_ids_use_the_unused_carried_share() {
        // The reservation is a ceiling on carried, not a floor: a light
        // carrier still fills the whole list with consumed proof.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        seed_advertised_carried(&store, 10);
        seed_consumed(&store, 600);

        let ids = store.core_digest_advertised_msg_ids().unwrap();
        assert_eq!(ids.len(), DIGEST_ADVERTISED_MSG_IDS_LIMIT as usize);
        let carried_count = ids.iter().filter(|id| id[0] != 0xEE).count();
        assert_eq!(carried_count, 10);
        assert_eq!(
            ids.len() - carried_count,
            DIGEST_ADVERTISED_MSG_IDS_LIMIT as usize - 10
        );
    }

    #[test]
    fn digest_advertised_msg_ids_covers_a_just_accepted_carry() {
        // Anti-live-lock: on an over-full queue the id we accepted a moment
        // ago must be in the next advertisement, or the peer re-offers it
        // forever while our oldest-first eviction throws it away again.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        seed_advertised_carried(&store, 600);
        let fresh = vec![0x7B_u8; 16];
        store
            .enqueue_carried_envelope(
                carried_envelope(&fresh, b"hint".to_vec(), 9_000_000),
                false,
                9_999,
                BIG_BUDGET,
            )
            .unwrap();

        let ids = store.core_digest_advertised_msg_ids().unwrap();
        assert!(ids.contains(&fresh));
    }

    #[test]
    fn confirm_carried_deliveries_removes_only_the_advertised_one_to_one_carry() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let peer_user_id = vec![5_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        let peer_hint_today = compute_recipient_hint(peer_user_id.clone(), now_ms);

        let advertised_id = vec![1_u8; 16];
        let unadvertised_id = vec![2_u8; 16];
        store
            .enqueue_carried_envelope(
                carried_envelope(&advertised_id, peer_hint_today.clone(), now_ms + 60_000),
                false,
                now_ms,
                BIG_BUDGET,
            )
            .unwrap();
        store
            .enqueue_carried_envelope(
                carried_envelope(&unadvertised_id, peer_hint_today, now_ms + 60_000),
                false,
                now_ms,
                BIG_BUDGET,
            )
            .unwrap();

        // Only the id the peer's digest actually advertised is proven
        // delivered; the other carry -- addressed to the same peer -- must
        // survive since we have no positive evidence for it yet. Confirmed by
        // an authenticated peer, so removal is permitted (CARRY-02).
        let removed = store
            .core_confirm_carried_deliveries(peer_user_id, vec![advertised_id], true, now_ms)
            .unwrap();

        assert_eq!(removed, 1);
        assert_eq!(store.carried_len().unwrap(), 1);
    }

    #[test]
    fn confirm_carried_deliveries_from_an_unauthenticated_peer_removes_nothing() {
        // CARRY-02 owner: a bare BLE HELLO/DIGEST is unauthenticated, so the
        // `peer_user_id` and advertised `msg_id`s are unsigned claims. A
        // spoofed HELLO naming a victim plus an observed id must NOT be able
        // to delete the victim's carried (possibly sole-copy) mail. An
        // unauthenticated confirm removes nothing; the same advertisement from
        // an authenticated peer still removes, proving the gate is the only
        // difference.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let peer_user_id = vec![5_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        let peer_hint_today = compute_recipient_hint(peer_user_id.clone(), now_ms);
        let advertised_id = vec![1_u8; 16];
        store
            .enqueue_carried_envelope(
                carried_envelope(&advertised_id, peer_hint_today, now_ms + 60_000),
                false,
                now_ms,
                BIG_BUDGET,
            )
            .unwrap();

        // Unauthenticated: the claim is ignored for removal purposes.
        let removed_unauth = store
            .core_confirm_carried_deliveries(
                peer_user_id.clone(),
                vec![advertised_id.clone()],
                false,
                now_ms,
            )
            .unwrap();
        assert_eq!(removed_unauth, 0);
        assert_eq!(store.carried_len().unwrap(), 1);

        // Same advertisement, now from an authenticated peer: removal fires.
        let removed_auth = store
            .core_confirm_carried_deliveries(peer_user_id, vec![advertised_id], true, now_ms)
            .unwrap();
        assert_eq!(removed_auth, 1);
        assert_eq!(store.carried_len().unwrap(), 0);
    }

    #[test]
    fn confirm_carried_deliveries_never_removes_a_group_addressed_carry() {
        // Even though the group envelope's msg_id is advertised, it must
        // survive: the confirm query is scoped to the peer's own recent-day
        // hints only, never a group's, so a group-hinted carry never even
        // becomes a candidate. Group carries have their own
        // mule-until-opened lifecycle (DESIGN.md §5.3/§6.5) -- the shared
        // family mailbox means other members can still need it even after
        // this one peer's digest proves THEY have it.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let peer_user_id = vec![5_u8; 16];
        let group_id = vec![7_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        let group_hint_today = compute_recipient_hint(group_id, now_ms);

        let group_msg_id = vec![3_u8; 16];
        store
            .enqueue_carried_envelope(
                carried_envelope(&group_msg_id, group_hint_today, now_ms + 60_000),
                true,
                now_ms,
                BIG_BUDGET,
            )
            .unwrap();

        let removed = store
            .core_confirm_carried_deliveries(peer_user_id, vec![group_msg_id], true, now_ms)
            .unwrap();

        assert_eq!(removed, 0);
        assert_eq!(store.carried_len().unwrap(), 1);
    }

    #[test]
    fn confirm_carried_deliveries_leaves_an_expired_carry_for_the_existing_pruner() {
        // An expired candidate is already excluded by
        // `carried_envelopes_for_hints`'s own `expiry > now_ms` filter, so
        // confirm can't touch it either way -- it still dies at expiry via
        // `prune_expired_carried`, not here.
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let peer_user_id = vec![5_u8; 16];
        let now_ms = 1_700_000_000_000_i64;
        let peer_hint_today = compute_recipient_hint(peer_user_id.clone(), now_ms);

        let expired_id = vec![1_u8; 16];
        store
            .enqueue_carried_envelope(
                carried_envelope(&expired_id, peer_hint_today, now_ms - 1),
                false,
                now_ms - 10_000,
                BIG_BUDGET,
            )
            .unwrap();

        let removed = store
            .core_confirm_carried_deliveries(peer_user_id, vec![expired_id], true, now_ms)
            .unwrap();

        assert_eq!(removed, 0);
        assert_eq!(store.carried_len().unwrap(), 1);
    }

    #[test]
    fn confirm_carried_deliveries_is_a_no_op_when_the_peer_advertises_nothing() {
        let store = MessageStore::open(":memory:".to_string()).unwrap();
        let removed = store
            .core_confirm_carried_deliveries(vec![5_u8; 16], vec![], true, 1_700_000_000_000)
            .unwrap();
        assert_eq!(removed, 0);
    }
}
