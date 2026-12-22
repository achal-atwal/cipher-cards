//! [`Sim`]: N peers of one room in one process, connected by the in-memory [`Network`].

use std::collections::BTreeMap;
use std::time::Duration;

use cipher_cards_core::{
    Digest, GamePlugin, Phase, PrivateHand, Revealed, Room, RoomSettings, Seat,
};
use cipher_cards_dealer::{
    Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup, InsecureTestDealer,
};
use cipher_cards_dealer_mental::{EncryptedDeck, HandVerifier, MentalDealer, MentalMsg};
use cipher_cards_protocol::testing::{test_key, test_name};
use cipher_cards_protocol::{
    CoSigned, KickMotion, MotionBody, ProtocolError, Quorum, Replica, RoomGenesis, RoomInput,
    Signature, SignedCheckpoint, SignedEnvelope, SigningKey, TimeoutMotion,
};
use cipher_cards_session::{DealerMode, DealerSeed, DealerWait, Session, SessionError};

use crate::{Network, Packet, SimError};

/// How to set up a simulated room.
#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Seats to fill (the creator is seat 0, the others join in order).
    pub seats: u8,
    /// Room settings (game, options, coins, timeout).
    pub settings: RoomSettings,
    /// Seeds the dealer's shuffles and the room nonce; same seed and moves ⇒ same log.
    pub seed: u64,
    /// Every peer's [`Session`] runs a [`MentalDealer`] instead of the insecure test dealer:
    /// at each hand start each seat publishes its key share, then each seat in turn its
    /// shuffle, then every dealer task is dealt with decryption shares, all as logged
    /// `RoomInput::Dealer`s. Every session checks and applies each before the envelope is
    /// accepted (peers outside the hand with a public [`HandVerifier`]), private cards come
    /// only from the owner's own dealer, and every session checks a `DealerDone` against
    /// the logged shares. The sim also checks that every connected session and a fresh
    /// [`HandVerifier`] of the log agree on the joint key, the initial deck and the
    /// shuffled deck. Dealer seeds are fixed per seat and seed (real sessions draw them
    /// from the OS).
    /// Shuffle proofs use the room's rounds (the settings' `shuffle_rounds`, else the
    /// game's default; Bluff: 40).
    pub mental: bool,
}

/// One simulated peer: a real [`Session`] (key, verified room copy, dealer, private hand)
/// plus the sim's connection state.
pub struct Peer {
    seat: Seat,
    session: Session,
    /// Dropped: its connection and replica are lost; the session's key, dealer secrets and
    /// private hand are kept, like a real peer's.
    dropped: bool,
    /// Whether its shuffles and shares are held back (see [`Sim::hold_dealer`]).
    held: bool,
}

impl Peer {
    /// The peer's seat.
    pub fn seat(&self) -> Seat {
        self.seat
    }

    /// Its replica; `None` while the peer is dropped (state lost, key kept).
    pub fn replica(&self) -> Option<&Replica> {
        (!self.dropped).then(|| self.session.replica())
    }

    /// Its session.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Its face-down cards for its latest hand (kept across a drop, like the dealer secret
    /// of a mental-poker peer).
    pub fn hand(&self) -> &PrivateHand {
        self.session.hand()
    }

    /// Its mental-poker dealer, if the sim runs one.
    pub fn dealer(&self) -> Option<&MentalDealer> {
        self.session.dealer()
    }

    /// Dealer messages it has yet to submit (oldest first).
    pub fn outbox(&self) -> &[DealerMsg] {
        self.session.outbox()
    }

    fn replica_ok(&self) -> Result<&Replica, SimError> {
        self.replica().ok_or(SimError::NotConnected(self.seat))
    }

    fn session_ok(&self) -> Result<&Session, SimError> {
        self.replica_ok().map(|_| &self.session)
    }

    /// The hand's dealer state this peer checks with: its own dealer if it is in `hand`,
    /// else its session's public verifier.
    fn hand_state(&self, hand: u32) -> Option<&HandVerifier> {
        match self.dealer() {
            Some(dealer) if dealer.hand() == Some(hand) => dealer.verifier(),
            _ => self.session.public_verifier(),
        }
    }
}

/// A fault to inject. Every variant must be rejected by the sequencer and by every peer that
/// receives it directly (as from a malicious sequencer), leaving all state unchanged.
#[derive(Clone, Debug)]
pub enum Fault {
    /// `seat` signs an action the rules reject (out of turn, illegal move, bad bytes).
    IllegalAction {
        /// Signer.
        seat: Seat,
        /// Encoded game action.
        action: Vec<u8>,
    },
    /// `seat` signs `input`, then a relay swaps the payload for `replacement`.
    TamperedPayload {
        /// Signer.
        seat: Seat,
        /// Signed input.
        input: RoomInput,
        /// Input put in its place.
        replacement: Box<RoomInput>,
    },
    /// `impostor` signs `input` but claims to be `seat`.
    ForgedSigner {
        /// Claimed seat.
        seat: Seat,
        /// Seat whose key actually signs.
        impostor: Seat,
        /// Signed input.
        input: RoomInput,
    },
    /// `seat` signs `input` and one signature byte is flipped in transit.
    CorruptSignature {
        /// Signer.
        seat: Seat,
        /// Signed input.
        input: RoomInput,
    },
    /// `seat` reports the front dealer task done with `cards` (e.g. not seated or connected,
    /// no task pending, or the wrong slots such as a private card).
    DealerReport {
        /// Reporter.
        seat: Seat,
        /// Reported public cards.
        cards: Revealed,
    },
    /// `seat` signs a dealer message (e.g. a corrupted key share, or one for another hand).
    DealerMessage {
        /// Signer.
        seat: Seat,
        /// Hand named in the message.
        hand: u32,
        /// Dealer payload.
        body: Vec<u8>,
    },
    /// `seat` submits a crafted kick `motion` (too few signatures, a non-voter's signature,
    /// forged or valid evidence, another hand).
    Kick {
        /// Submitter.
        seat: Seat,
        /// The motion.
        motion: KickMotion,
    },
    /// `seat` signs `input` as is: a crafted timeout or handover motion, an oversized
    /// action, anything else the room must refuse.
    Signed {
        /// Signer.
        seat: Seat,
        /// Signed input.
        input: RoomInput,
    },
}

/// How each party rejected an injected fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultReport {
    /// The sequencer's rejection when the fault was submitted for ordering.
    pub sequencer: ProtocolError,
    /// Each connected peer's rejection when the fault was delivered directly.
    pub peers: BTreeMap<Seat, ProtocolError>,
}

/// N peers of one room in one process. Synchronous and deterministic: every step delivers
/// all packets, then checks that all connected peers agree.
///
/// Roles: the **sequencer** (initially the host, seat 0) orders submitted envelopes and
/// rebroadcasts the accepted ones; its session signs `DealerDone` reports and, without
/// mental dealing, drives the insecure test dealer (a central dealer service). At every
/// hand end each voter (seated, connected peer) records and signs a checkpoint; the
/// sequencer collects the signatures and every peer checks the quorum. The sequencer also
/// proposes kicks ([`kick`](Self::kick)) and timeouts ([`timeout`](Self::timeout)), and a
/// new host its handover ([`drop_peer`](Self::drop_peer)), which the other peers co-sign
/// after checking them against their own clock and log. Time is simulated
/// ([`advance`](Self::advance)).
pub struct Sim {
    genesis: RoomGenesis,
    plugins: Vec<Box<dyn GamePlugin>>,
    peers: BTreeMap<Seat, Peer>,
    net: Network,
    sequencer: Seat,
    dealer: InsecureTestDealer,
    shuffled: Option<u32>,
    mental: bool,
    /// Config seed, for the per-seat test dealer seeds.
    seed: u64,
    /// Last hand whose dealer transcript (key setup and shuffles) was checked from the log
    /// alone.
    transcript_verified: Option<u32>,
    checkpoints: Vec<SignedCheckpoint>,
    sequencer_rejection: Option<(Seat, ProtocolError)>,
    peer_rejections: BTreeMap<Seat, ProtocolError>,
    /// The simulated clock every session's [`Session::dealer_wait`] is read with.
    now: Duration,
    /// Peers trim their logs at co-signed checkpoints ([`set_trim`](Self::set_trim)).
    trim: bool,
}

impl Sim {
    /// Creates the room (seat 0 = creator and sequencer) and seats `config.seats` peers,
    /// each joining with its own key after replaying the log so far. `plugin` must be the
    /// game named in the settings. The game is not started.
    pub fn new(config: SimConfig, plugin: Box<dyn GamePlugin>) -> Result<Self, SimError> {
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&config.seed.to_le_bytes());
        let mut nonce = [0u8; 16];
        nonce[..8].copy_from_slice(&config.seed.to_le_bytes());
        let creator = test_key(0);
        let genesis = RoomGenesis::new(
            config.settings,
            creator.verifying_key(),
            test_name(0),
            nonce,
        );
        let mut sim = Sim {
            genesis: genesis.clone(),
            plugins: vec![plugin],
            peers: BTreeMap::new(),
            net: Network::new(),
            sequencer: Seat(0),
            dealer: InsecureTestDealer::new(seed),
            shuffled: None,
            mental: config.mental,
            seed: config.seed,
            transcript_verified: None,
            checkpoints: Vec::new(),
            sequencer_rejection: None,
            peer_rejections: BTreeMap::new(),
            now: Duration::ZERO,
            trim: false,
        };
        let host = Session::create(creator, genesis, sim.mode(Seat(0))).map_err(|error| {
            SimError::Session {
                seat: Seat(0),
                error,
            }
        })?;
        sim.add_peer(Seat(0), host);
        for s in 1..config.seats {
            sim.join(Seat(s))?;
        }
        Ok(sim)
    }

    /// `seat`'s dealer mode. Test seeds: a real session draws its seed from the OS CSPRNG
    /// ([`DealerSeed::from_os`]).
    fn mode(&self, seat: Seat) -> DealerMode {
        if !self.mental {
            return DealerMode::Trusted;
        }
        let mut dealer_seed = [0xd5; 32];
        dealer_seed[..8].copy_from_slice(&self.seed.to_le_bytes());
        dealer_seed[8] = seat.index();
        DealerMode::Mental(DealerSeed::fixed(dealer_seed))
    }

    fn add_peer(&mut self, seat: Seat, session: Session) {
        self.net.connect(seat);
        self.peers.insert(
            seat,
            Peer {
                seat,
                session,
                dropped: false,
                held: false,
            },
        );
    }

    /// A new player takes `seat` with its own key: its session replays and verifies the
    /// sequencer's log, then it sequences its `Join`. In the lobby it is seated; during a
    /// game it waits as a pending seat for the next hand, checking the current hand's
    /// dealer traffic publicly. If the room refuses, the peer is removed again.
    pub fn join(&mut self, seat: Seat) -> Result<(), SimError> {
        if self.peers.contains_key(&seat) {
            return Err(SimError::SeatTaken(seat));
        }
        let replica = self.replay_sequencer(seat)?;
        let session = Session::new(seat, test_key(seat.index()), replica, self.mode(seat))
            .map_err(|error| SimError::Session { seat, error })?;
        let join = RoomInput::Join {
            key: session.verifying_key(),
            name: test_name(seat.index()),
        };
        self.add_peer(seat, session);
        if let Err(e) = self.sequence(seat, &join) {
            self.net.disconnect(seat);
            self.peers.remove(&seat);
            return Err(e);
        }
        self.run_dealer()
    }

    /// The sequencer moves to kick `seat` (FR-21) and sequences the motion: its session
    /// proposes it ([`Session::propose_kick`]: the seat's rejected dealer message or
    /// illegal action as evidence, else a stall past the deadline), every other connected
    /// peer checks the grounds itself and co-signs ([`Session::endorse_kick`]; refusals are
    /// skipped), and every peer accepts it only with a majority of the voters. The hand is
    /// aborted and the seat removed for the rest of the game; the kicked peer is
    /// disconnected (as the network layer will do) and every peer rejects anything it signs
    /// from then on.
    /// Returns the sequenced motion.
    pub fn kick(&mut self, seat: Seat) -> Result<KickMotion, SimError> {
        let now = self.now;
        let plugins = std::mem::take(&mut self.plugins);
        let refs: Vec<&dyn GamePlugin> = plugins.iter().map(|p| p.as_ref()).collect();
        let motion = self.motion(
            |session| session.propose_kick(seat, now, &refs),
            |session, motion| session.endorse_kick(motion, now, &refs),
        );
        drop(refs);
        self.plugins = plugins;
        let motion = motion?;
        let proposer = self.sequencer;
        self.sequence(proposer, &RoomInput::Kick(motion.clone()))?;
        self.net.disconnect(seat);
        if let Some(peer) = self.peers.get_mut(&seat) {
            peer.dropped = true;
        }
        Ok(motion)
    }

    /// The sequencer's session proposes a motion; every other connected peer endorses it
    /// on its own grounds (refusals are skipped) and the sequencer adds the signatures.
    fn motion<B: MotionBody>(
        &mut self,
        propose: impl FnOnce(&mut Session) -> Result<CoSigned<B>, SessionError>,
        mut endorse: impl FnMut(&mut Session, &CoSigned<B>) -> Result<Signature, SessionError>,
    ) -> Result<CoSigned<B>, SimError> {
        let proposer = self.sequencer;
        let peer = self
            .peers
            .get_mut(&proposer)
            .filter(|p| !p.dropped)
            .ok_or(SimError::NotConnected(proposer))?;
        let mut motion = propose(&mut peer.session).map_err(|error| SimError::Session {
            seat: proposer,
            error,
        })?;
        let connected = self.net.connected().clone();
        let mut sigs = Vec::new();
        for (&s, peer) in self.peers.iter_mut() {
            if s == proposer || peer.dropped || !connected.contains(s) {
                continue;
            }
            if let Ok(sig) = endorse(&mut peer.session, &motion) {
                sigs.push((s, sig));
            }
        }
        let seq = self.sequencer_replica()?;
        let electorate = seq.electorate();
        for (s, sig) in sigs {
            motion.add_signature(&seq.room_id(), s, sig, seq.keys(), &electorate)?;
        }
        Ok(motion)
    }

    /// The simulated clock.
    pub fn now(&self) -> Duration {
        self.now
    }

    /// Moves the simulated clock forward by `by`; every connected session then observes the
    /// time (its stall and rejoin clocks), as an app does on its timer.
    pub fn advance(&mut self, by: Duration) {
        self.now += by;
        self.observe_waits();
    }

    /// Who the current hand's dealing is waiting on, by `seat`'s own session and the
    /// simulated clock.
    pub fn dealer_wait(&mut self, seat: Seat) -> Result<Option<DealerWait>, SimError> {
        let now = self.now;
        let peer = self
            .peers
            .get_mut(&seat)
            .filter(|p| !p.dropped)
            .ok_or(SimError::NotConnected(seat))?;
        Ok(peer.session.dealer_wait(now))
    }

    /// Every connected session observes the current time ([`Session::observe`]), so each
    /// sees a dealing stage start, or a seat drop, when the envelope that starts it arrives.
    fn observe_waits(&mut self) {
        let (now, connected) = (self.now, self.net.connected().clone());
        for (&seat, peer) in self.peers.iter_mut() {
            if !peer.dropped && connected.contains(seat) {
                peer.session.observe(now);
            }
        }
    }

    fn plugin_refs(&self) -> Vec<&dyn GamePlugin> {
        self.plugins.iter().map(|p| p.as_ref()).collect()
    }

    /// A replica rebuilt from what the sequencer serves: its log, after its snapshot if it
    /// trimmed.
    fn replay_sequencer(&self, seat: Seat) -> Result<Replica, SimError> {
        let seq = self.sequencer_replica()?;
        Replica::replay_from(
            self.genesis.clone(),
            seq.snapshot(),
            seq.log().entries(),
            &self.plugin_refs(),
        )
        .map_err(|e| SimError::Session {
            seat,
            error: e.into(),
        })
    }

    /// With trimming on, every peer trims its log at each co-signed checkpoint to the
    /// confirmed checkpoint before it, keeping one hand ([`Replica::trim`]); joiners and
    /// rejoiners then start from the sequencer's snapshot. Off by default.
    pub fn set_trim(&mut self, on: bool) {
        self.trim = on;
    }

    /// The host swaps the players in seats `a` and `b` (lobby only). Every peer's key moves
    /// with it, so the sim moves the two peers (and the sequencer role) to their new seats;
    /// each session follows its key on its own, which is checked.
    pub fn swap_seats(&mut self, a: Seat, b: Seat) -> Result<(), SimError> {
        let host = self.sequencer;
        self.sequence(host, &RoomInput::SwapSeats(a, b))?;
        let (Some(mut at_a), Some(mut at_b)) = (self.peers.remove(&a), self.peers.remove(&b))
        else {
            return Err(SimError::NotConnected(a));
        };
        (at_a.seat, at_b.seat) = (b, a);
        for peer in [at_a, at_b] {
            if peer.session.seat() != peer.seat {
                return Err(SimError::NotConnected(peer.seat));
            }
            self.peers.insert(peer.seat, peer);
        }
        if self.sequencer == a || self.sequencer == b {
            self.sequencer = if self.sequencer == a { b } else { a };
        }
        self.agreement().map(|_| ())
    }

    /// The host starts the game; the first deal follows.
    pub fn start(&mut self) -> Result<(), SimError> {
        let host = self.sequencer;
        self.sequence(host, &RoomInput::Start)?;
        self.run_dealer()
    }

    /// `seat` submits an encoded game action; any resulting dealer work follows.
    pub fn act(&mut self, seat: Seat, action: &[u8]) -> Result<(), SimError> {
        self.sequence(seat, &RoomInput::Act(action.to_vec()))?;
        self.run_dealer()
    }

    /// `seat` signs `input` against its own log and submits it to the sequencer, which
    /// orders and rebroadcasts it. Does not run the dealer (see [`run_dealer`](Self::run_dealer)).
    /// Records and signs a checkpoint if the input ended a hand, then checks agreement.
    pub fn sequence(&mut self, seat: Seat, input: &RoomInput) -> Result<(), SimError> {
        self.peer(seat)?.session_ok()?;
        let env = self
            .peers
            .get_mut(&seat)
            .ok_or(SimError::NotConnected(seat))?
            .session
            .sign(input)
            .map_err(|error| SimError::Session { seat, error })?;
        self.submit(seat, env.to_bytes()?)
    }

    fn submit(&mut self, from: Seat, bytes: Vec<u8>) -> Result<(), SimError> {
        let before = self.hand_marker()?;
        self.net.send(from, self.sequencer, Packet::Submit(bytes));
        self.pump()?;
        if let Some((seat, error)) = self.sequencer_rejection.take() {
            return Err(SimError::Rejected { seat, error });
        }
        if let Some((&seat, error)) = self.peer_rejections.iter().next() {
            return Err(SimError::PeerRejected {
                seat,
                error: error.clone(),
            });
        }
        if self.hand_ended(before)? {
            self.checkpoint()?;
        }
        self.observe_waits();
        self.agreement().map(|_| ())
    }

    /// `(hand number, hand finished)` at the sequencer.
    fn hand_marker(&self) -> Result<(u32, bool), SimError> {
        let room = self.sequencer_replica()?.room();
        let finished = matches!(room.phase(), Phase::HandAborted | Phase::Ended { .. });
        Ok((room.hand_number(), finished))
    }

    fn hand_ended(&self, (hand, finished): (u32, bool)) -> Result<bool, SimError> {
        let (now_hand, now_finished) = self.hand_marker()?;
        // A hand ends when the room finishes it (abort / game over) or goes straight on to the
        // next hand (`HandOver`); leaving `HandAborted` for a new hand is a start, not an end.
        Ok(!finished && (now_finished || (hand > 0 && now_hand > hand)))
    }

    /// Delivers every queued packet.
    fn pump(&mut self) -> Result<(), SimError> {
        while let Some((to, from, packet)) = self.net.receive() {
            let plugins: Vec<&dyn GamePlugin> = self.plugins.iter().map(|p| p.as_ref()).collect();
            let Some(peer) = self.peers.get_mut(&to) else {
                continue;
            };
            if peer.dropped {
                continue;
            }
            let fatal = |error| SimError::Session { seat: to, error };
            match packet {
                Packet::Submit(bytes) => match peer.session.receive_bytes(&bytes, &plugins) {
                    Ok(()) => self.net.broadcast(to, &Packet::Envelope(bytes)),
                    Err(SessionError::Rejected(error)) => {
                        self.sequencer_rejection = Some((from, error));
                    }
                    Err(error) => return Err(fatal(error)),
                },
                Packet::Envelope(bytes) => match peer.session.receive_bytes(&bytes, &plugins) {
                    Ok(()) => {}
                    Err(SessionError::Rejected(error)) => {
                        self.peer_rejections.insert(to, error);
                    }
                    Err(error) => return Err(fatal(error)),
                },
                Packet::Private { hand, slot, card } => peer
                    .session
                    .receive_private(hand, slot, card)
                    .map_err(fatal)?,
                Packet::Released { hand, slot } => {
                    peer.session.release_private(hand, slot).map_err(fatal)?
                }
            }
        }
        Ok(())
    }

    /// Runs the room's dealer tasks until none is pending (or the room is paused, or, with
    /// mental dealing, a held or missing seat's messages are needed). With mental dealing,
    /// flushes the peers' dealer messages and sequences the sequencer's own dealer's
    /// `DealerDone` for each finished task. Otherwise the sequencer runs the insecure test
    /// dealer: shuffles at each new hand, sends private cards to their owners only and
    /// sequences each task's `DealerDone`.
    pub fn run_dealer(&mut self) -> Result<(), SimError> {
        loop {
            self.flush_dealer_messages()?;
            let room = self.sequencer_replica()?.room();
            if !matches!(room.phase(), Phase::Dealing | Phase::Playing) {
                return Ok(());
            }
            let Some(task) = room.dealer_task().cloned() else {
                return Ok(());
            };
            let hand = room.hand_number();
            if self.mental {
                let sequencer = self.sequencer;
                let done = self
                    .peers
                    .get_mut(&sequencer)
                    .and_then(|p| p.session.take_report());
                let Some(cards) = done else {
                    return Ok(());
                };
                self.sequence(sequencer, &RoomInput::DealerDone(cards))?;
                continue;
            }
            if self.shuffled != Some(hand) {
                let setup = HandSetup::for_room(room)?.ok_or(SimError::Decode("hand setup"))?;
                self.dealer.handle(DealerInput::Shuffle(setup))?;
                self.shuffled = Some(hand);
            }
            let mut done = Revealed::new();
            for out in self.dealer.handle(DealerInput::Task(task))? {
                match out {
                    DealerOutput::Private { seat, slot, card } => {
                        self.net
                            .send(self.sequencer, seat, Packet::Private { hand, slot, card });
                    }
                    DealerOutput::Released { seat, slot } => {
                        self.net
                            .send(self.sequencer, seat, Packet::Released { hand, slot });
                    }
                    DealerOutput::Done(cards) => done = cards,
                    // The insecure test dealer exchanges no dealer messages.
                    DealerOutput::Send(_) => {}
                }
            }
            self.pump()?;
            let sequencer = self.sequencer;
            self.sequence(sequencer, &RoomInput::DealerDone(done))?;
        }
    }

    /// Signs and submits the peers' queued dealer messages (see
    /// [`run_dealer`](Self::run_dealer)) without reporting a finished task, so tests can
    /// inject faults while its `DealerDone` is due.
    pub fn flush_dealer(&mut self) -> Result<(), SimError> {
        self.flush_dealer_messages()
    }

    /// Signs and submits every connected, unheld peer's queued dealer messages for the
    /// current hand (seat order, FIFO; accepting one may queue the next seat's shuffle), then
    /// checks the dealer transcript once every seat has shuffled.
    fn flush_dealer_messages(&mut self) -> Result<(), SimError> {
        loop {
            let connected = self.net.connected().clone();
            let next = self.peers.iter_mut().find_map(|(&seat, peer)| {
                if !connected.contains(seat) || peer.dropped {
                    return None;
                }
                let held = peer.held;
                let msg = peer
                    .session
                    .take_dealer_message(|m| !(held && is_holdable(seat, m)))?;
                Some((seat, msg))
            });
            let Some((seat, msg)) = next else {
                return self.verify_dealer_transcript();
            };
            let input = RoomInput::Dealer {
                hand: msg.hand,
                body: msg.body,
            };
            self.sequence(seat, &input)?;
        }
    }

    /// Once every seat of the current hand has shuffled, replays the hand's logged dealer
    /// messages into a fresh [`HandVerifier`] (as a spectator would) and checks that every
    /// connected seat's dealer holds the same joint key, initial deck and shuffled deck. Once
    /// per hand.
    fn verify_dealer_transcript(&mut self) -> Result<(), SimError> {
        if !self.mental {
            return Ok(());
        }
        let replica = self.sequencer_replica()?;
        let room = replica.room();
        let hand = room.hand_number();
        if !in_hand(room) || self.transcript_verified == Some(hand) {
            return Ok(());
        }
        let setup = HandSetup::for_room(room)?.ok_or(SimError::Decode("hand setup"))?;
        let mut public = HandVerifier::new(replica.room_id().0, setup);
        for (from, body) in replica.dealer_messages(hand)? {
            public.receive(from, &DealerMsg { hand, body })?;
        }
        if !public.is_shuffled() {
            return Ok(());
        }
        let commitment =
            |deck: Option<&EncryptedDeck>| Digest(deck.map_or([0; 32], EncryptedDeck::commitment));
        for peer in self.connected_peers() {
            let seat = peer.seat;
            let Some(dealer) = peer.hand_state(hand) else {
                continue;
            };
            let checks = [
                (
                    "joint key",
                    public.joint_key().map(|j| j.public().to_bytes()),
                    dealer.joint_key().map(|j| j.public().to_bytes()),
                ),
                (
                    "initial deck",
                    Some(commitment(public.initial_deck()).0),
                    Some(commitment(dealer.initial_deck()).0),
                ),
                (
                    "shuffled deck",
                    Some(commitment(public.deck()).0),
                    Some(commitment(dealer.deck()).0),
                ),
            ];
            for (what, expected, got) in checks {
                if expected != got {
                    return Err(SimError::Disagreement {
                        seat,
                        what,
                        expected: Digest(expected.unwrap_or([0; 32])),
                        got: Digest(got.unwrap_or([0; 32])),
                    });
                }
            }
        }
        self.transcript_verified = Some(hand);
        Ok(())
    }

    /// Holds back (`true`) or releases `seat`'s shuffle, decryption shares and hand-overs: a
    /// held seat still publishes its key share, but its other queued messages are not submitted,
    /// so tests can inject faults while they are due. Releasing does not flush; the next
    /// [`run_dealer`](Self::run_dealer) does.
    pub fn hold_dealer(&mut self, seat: Seat, held: bool) -> Result<(), SimError> {
        self.peers
            .get_mut(&seat)
            .ok_or(SimError::NotConnected(seat))?
            .held = held;
        Ok(())
    }

    /// Every voter (seated, connected peer) records a checkpoint and signs it; the sequencer
    /// collects the signatures and every connected peer verifies the result and an `All`
    /// quorum of the voters. Pending, removed and kicked peers never sign (their sessions
    /// refuse), and disconnected seats sign after rejoining, outside the simulator.
    fn checkpoint(&mut self) -> Result<(), SimError> {
        let electorate = self.sequencer_replica()?.electorate();
        let voters = &electorate.voters;
        let mut signed: Vec<(Seat, SignedCheckpoint, Signature)> = Vec::new();
        for (&seat, peer) in self.peers.iter_mut() {
            if peer.dropped {
                continue;
            }
            if !voters.contains(seat) {
                if self.trim {
                    peer.session
                        .record_checkpoint()
                        .map_err(|error| SimError::Session { seat, error })?;
                }
                continue;
            }
            let (cp, sig) = peer
                .session
                .sign_checkpoint()
                .map_err(|error| SimError::Session { seat, error })?;
            signed.push((seat, cp, sig));
        }
        let seq = self.sequencer_replica()?;
        let mut agg = signed
            .iter()
            .find(|(seat, ..)| *seat == self.sequencer)
            .map(|(_, cp, _)| cp.clone())
            .ok_or(SimError::NotConnected(self.sequencer))?;
        agg.sigs.clear();
        for (seat, cp, sig) in signed {
            if cp.checkpoint != agg.checkpoint || cp.head != agg.head {
                return Err(SimError::Disagreement {
                    seat,
                    what: "checkpoint",
                    expected: agg.checkpoint.state_hash,
                    got: cp.checkpoint.state_hash,
                });
            }
            agg.add_signature(seat, sig, seq.keys(), &electorate)?;
        }
        for peer in self.connected_peers() {
            let replica = peer.replica_ok()?;
            agg.verify_against(&replica.room_id(), replica.log())?;
            agg.check_quorum(replica.keys(), &replica.electorate(), Quorum::All)?;
        }
        if self.trim {
            let plugins: Vec<&dyn GamePlugin> = self.plugins.iter().map(|p| p.as_ref()).collect();
            let connected = self.net.connected();
            for (&seat, peer) in self.peers.iter_mut() {
                if peer.dropped || !connected.contains(seat) {
                    continue;
                }
                let fatal = |error| SimError::Session { seat, error };
                peer.session
                    .confirm_checkpoint(&agg, Quorum::All)
                    .map_err(fatal)?;
                peer.session.trim(&plugins).map_err(fatal)?;
            }
        }
        self.checkpoints.push(agg);
        Ok(())
    }

    /// Checks that every connected peer has the sequencer's state hash and log head; returns
    /// the state hash.
    pub fn agreement(&self) -> Result<Digest, SimError> {
        let seq = self.sequencer_replica()?;
        let (state, head) = (seq.room().state_hash()?, seq.log().head());
        for peer in self.connected_peers() {
            let replica = peer.replica_ok()?;
            let got = replica.room().state_hash()?;
            if got != state {
                return Err(SimError::Disagreement {
                    seat: peer.seat,
                    what: "state hash",
                    expected: state,
                    got,
                });
            }
            if replica.log().head() != head {
                return Err(SimError::Disagreement {
                    seat: peer.seat,
                    what: "log head",
                    expected: head,
                    got: replica.log().head(),
                });
            }
        }
        Ok(state)
    }

    /// `seat` drops: its connection and replica are lost (its key and private hand are
    /// kept). The sequencer — or, if the sequencer dropped, the next connected seat, which
    /// becomes the new host and sequencer — reports the `Disconnect`. A new host then
    /// proposes a `HostHandover` ([`Session::propose_handover`]) that the other connected
    /// peers co-sign against their own logs ([`Session::endorse_handover`]).
    pub fn drop_peer(&mut self, seat: Seat) -> Result<(), SimError> {
        self.peer(seat)?.replica_ok()?;
        let reporter = if seat == self.sequencer {
            let room = self.sequencer_replica()?.room();
            let start = room
                .seats()
                .next_after(seat)
                .ok_or(SimError::NotConnected(seat))?;
            room.seats()
                .turn_order_from(start)
                .find(|&s| s != seat && self.net.connected().contains(s))
                .ok_or(SimError::NotConnected(seat))?
        } else {
            self.sequencer
        };
        self.net.disconnect(seat);
        if let Some(peer) = self.peers.get_mut(&seat) {
            peer.dropped = true;
        }
        let handover = reporter != self.sequencer;
        self.sequencer = reporter;
        self.sequence(reporter, &RoomInput::Disconnect(seat))?;
        if handover {
            let motion = self.motion(
                |session| session.propose_handover(),
                |session, motion| session.endorse_handover(motion),
            )?;
            self.sequence(reporter, &RoomInput::HostHandover(motion))?;
        }
        Ok(())
    }

    /// A dropped `seat` comes back with the same key: it fetches the log from the
    /// sequencer, replays and verifies it, reconnects and sends `Reconnect`. A removed seat
    /// (kicked or timed out) is refused and disconnected again.
    pub fn rejoin(&mut self, seat: Seat) -> Result<(), SimError> {
        if !self.peer(seat)?.dropped {
            return Err(SimError::NotConnected(seat));
        }
        let replica = self.replay_sequencer(seat)?;
        if let Some(peer) = self.peers.get_mut(&seat) {
            peer.session
                .resync_replica(replica)
                .map_err(|error| SimError::Session { seat, error })?;
            peer.dropped = false;
        }
        self.net.connect(seat);
        if let Err(e) = self.sequence(seat, &RoomInput::Reconnect) {
            self.net.disconnect(seat);
            if let Some(peer) = self.peers.get_mut(&seat) {
                peer.dropped = true;
            }
            return Err(e);
        }
        self.run_dealer()
    }

    /// The sequencer moves to time out dropped `seat` (hand aborted, seat removed): its
    /// session proposes it once its own clock shows the rejoin deadline passed
    /// ([`Session::propose_timeout`]), every other connected peer co-signs on its own clock
    /// ([`Session::endorse_timeout`]), and every peer accepts it only with a majority of
    /// the voters. Returns the sequenced motion.
    pub fn timeout(&mut self, seat: Seat) -> Result<TimeoutMotion, SimError> {
        let now = self.now;
        let motion = self.motion(
            |session| session.propose_timeout(seat, now),
            |session, motion| session.endorse_timeout(motion, now),
        )?;
        let sequencer = self.sequencer;
        self.sequence(sequencer, &RoomInput::Timeout(motion.clone()))?;
        Ok(motion)
    }

    /// The sequencer starts the next hand after an abort; the deal follows.
    pub fn next_hand(&mut self) -> Result<(), SimError> {
        let sequencer = self.sequencer;
        self.sequence(sequencer, &RoomInput::NextHand)?;
        self.run_dealer()
    }

    /// Injects `fault`: submits it to the sequencer, then delivers it directly to every
    /// connected peer. Fails with [`SimError::FaultAccepted`] if anyone accepts it.
    pub fn inject(&mut self, fault: Fault) -> Result<FaultReport, SimError> {
        let before = self.agreement()?;
        let seq = self.sequencer_replica()?;
        let (room_id, log) = (seq.room_id(), seq.log());
        let sign = |key: &SigningKey, seat: Seat, input: &RoomInput| {
            SignedEnvelope::sign_next(key, room_id, log, seat, input)
        };
        let (from, env) = match fault {
            Fault::IllegalAction { seat, action } => (
                seat,
                sign(&test_key(seat.index()), seat, &RoomInput::Act(action))?,
            ),
            Fault::TamperedPayload {
                seat,
                input,
                replacement,
            } => {
                let mut env = sign(&test_key(seat.index()), seat, &input)?;
                env.payload = replacement.to_bytes()?;
                (seat, env)
            }
            Fault::ForgedSigner {
                seat,
                impostor,
                input,
            } => (seat, sign(&test_key(impostor.index()), seat, &input)?),
            Fault::CorruptSignature { seat, input } => {
                let mut env = sign(&test_key(seat.index()), seat, &input)?;
                let mut bytes = env.sig.to_bytes();
                bytes[0] ^= 1;
                env.sig = Signature::from_bytes(&bytes);
                (seat, env)
            }
            Fault::DealerReport { seat, cards } => (
                seat,
                sign(&test_key(seat.index()), seat, &RoomInput::DealerDone(cards))?,
            ),
            Fault::DealerMessage { seat, hand, body } => (
                seat,
                sign(
                    &test_key(seat.index()),
                    seat,
                    &RoomInput::Dealer { hand, body },
                )?,
            ),
            Fault::Kick { seat, motion } => (
                seat,
                sign(&test_key(seat.index()), seat, &RoomInput::Kick(motion))?,
            ),
            Fault::Signed { seat, input } => (seat, sign(&test_key(seat.index()), seat, &input)?),
        };
        let bytes = env.to_bytes()?;

        self.net
            .send(from, self.sequencer, Packet::Submit(bytes.clone()));
        self.pump()?;
        let sequencer = match self.sequencer_rejection.take() {
            Some((_, error)) => error,
            None => return Err(SimError::FaultAccepted(self.sequencer)),
        };
        let targets: Vec<Seat> = self.net.connected().iter().collect();
        for &to in &targets {
            self.net.send(from, to, Packet::Envelope(bytes.clone()));
        }
        self.pump()?;
        let peers = std::mem::take(&mut self.peer_rejections);
        if let Some(&accepted) = targets.iter().find(|s| !peers.contains_key(s)) {
            return Err(SimError::FaultAccepted(accepted));
        }
        let after = self.agreement()?;
        if after != before {
            return Err(SimError::FaultAccepted(self.sequencer));
        }
        Ok(FaultReport { sequencer, peers })
    }

    /// The peer at `seat`.
    pub fn peer(&self, seat: Seat) -> Result<&Peer, SimError> {
        self.peers.get(&seat).ok_or(SimError::NotConnected(seat))
    }

    fn connected_peers(&self) -> impl Iterator<Item = &Peer> + '_ {
        self.peers
            .values()
            .filter(|p| self.net.connected().contains(p.seat))
    }

    fn sequencer_replica(&self) -> Result<&Replica, SimError> {
        self.peer(self.sequencer)?.replica_ok()
    }

    /// The seat currently ordering envelopes (the host).
    pub fn sequencer(&self) -> Seat {
        self.sequencer
    }

    /// The sequencer's replica (the reference copy of the room).
    pub fn replica(&self) -> Result<&Replica, SimError> {
        self.sequencer_replica()
    }

    /// Signed hand-end checkpoints, oldest first.
    pub fn checkpoints(&self) -> &[SignedCheckpoint] {
        &self.checkpoints
    }

    /// The network (delivery counters).
    pub fn network(&self) -> &Network {
        &self.net
    }

    /// `seat`'s encoded game view, computed by its session from its own replica and private
    /// hand.
    pub fn view(&self, seat: Seat) -> Result<Vec<u8>, SimError> {
        self.peer(seat)?
            .session_ok()?
            .view()
            .map_err(|error| SimError::Session { seat, error })
    }

    /// `seat`'s encoded legal actions, from its own replica and private hand.
    pub fn legal_actions(&self, seat: Seat) -> Result<Vec<Vec<u8>>, SimError> {
        self.peer(seat)?
            .session_ok()?
            .legal_actions()
            .map_err(|error| SimError::Session { seat, error })
    }
}

/// Whether [`Sim::hold_dealer`] holds `msg` back: a shuffle, decryption shares or
/// hand-overs.
fn is_holdable(seat: Seat, msg: &DealerMsg) -> bool {
    matches!(
        MentalMsg::from_dealer_msg(seat, msg),
        Ok(MentalMsg::Shuffle(_)
            | MentalMsg::Shares(_)
            | MentalMsg::Transfer(_)
            | MentalMsg::HeldShares(_))
    )
}

/// Whether `room` has a hand in progress (dealer messages are accepted).
fn in_hand(room: &Room) -> bool {
    matches!(
        room.phase(),
        Phase::Dealing | Phase::Playing | Phase::Paused { .. }
    )
}
