//! Verifiable shuffles: each seat re-randomizes and permutes the deck, then proves it did
//! without revealing how.
//!
//! A shuffle of deck `D` under the joint key `PK` is `E_i = D_{π(i)} ⊕ Z(ρ_i)`, where `π` is
//! a secret permutation, `ρ_i` secret scalars and `Z(ρ) = (ρ·G, ρ·PK)` an encryption of the
//! identity (so every card stays the same card but no ciphertext can be matched to its
//! input). The proof is behind [`ShuffleProofSystem`], so proof systems are swappable; the
//! wire carries a [`ShuffleProof`] tagged by system and the room fixes one
//! [`ShuffleProofConfig`].
//!
//! Implemented: [`CutAndChoose`], a non-interactive (Fiat–Shamir) cut-and-choose proof with
//! `k` rounds. Round `j` commits to a fresh shuffle `F_j` of the *input* `D`. A challenge bit
//! from the transcript then asks the prover either to open `D → F_j` (it reveals the 32-byte
//! seed of that shuffle) or `E → F_j` (it reveals the composed permutation and
//! re-randomizers). A prover who can answer both for one round knows `D → E`, so a false
//! shuffle passes each round with probability 1/2: soundness `2^-k`. The proof is
//! compressed: commitments are not sent; the verifier recomputes every `F_j` from the
//! openings and checks that they hash to the challenge bits the openings answer.
//!
//! The rounds are independent until they are absorbed into the transcript, so prove and
//! verify hand them to an [`Executor`] (several cores, if the caller supplies them) and
//! absorb the results in round order: the proof bytes do not depend on the executor.
//!
//! **Grinding.** Under Fiat–Shamir a cheater can retry commitments offline until the
//! challenge happens to match, at about `2^k` hash-and-shuffle attempts. The transcript binds
//! room, hand, seat, the input deck and the round count, so attempts cannot start before the
//! input deck exists, but low `k` is still weak: [`MIN_ROUNDS`] is a hard floor and
//! [`DEFAULT_ROUNDS`] the recommended setting. Bayer–Groth (logarithmic-size, `2^-128`
//! soundness) is planned behind the same interface once NFR-5 benchmarks show it is needed.

use std::fmt;

use cipher_cards_core::{Seat, SeatSet, ShuffleRounds};
use curve25519_dalek::ristretto::{RistrettoBasepointTable, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use merlin::Transcript;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroize;

use crate::executor::{map, Sequential};
use crate::{Ciphertext, EncryptedDeck, Executor, PublicKey, TRANSCRIPT_LABEL};

/// Hard floor for cut-and-choose rounds: `2^-40` soundness, about `2^40` grinding attempts
/// ([`ShuffleRounds::MIN`], the room-level bound).
pub const MIN_ROUNDS: u16 = ShuffleRounds::MIN.get();
/// Recommended rounds: `2^-80` soundness ([`ShuffleRounds::DEFAULT`]).
pub const DEFAULT_ROUNDS: u16 = ShuffleRounds::DEFAULT.get();
/// Upper bound, capping the work a proof can demand from every verifier
/// ([`ShuffleRounds::MAX`]).
pub const MAX_ROUNDS: u16 = ShuffleRounds::MAX.get();

/// Why a shuffle or its proof was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ShuffleError {
    /// A round count outside `MIN_ROUNDS..=MAX_ROUNDS`.
    #[error("{0} cut-and-choose rounds is outside {MIN_ROUNDS}..={MAX_ROUNDS}")]
    Rounds(u16),
    /// The proof uses another round count than the room.
    #[error("proof has {got} rounds, the room uses {expected}")]
    RoundsMismatch {
        /// The room's round count.
        expected: u16,
        /// Rounds in the proof.
        got: u16,
    },
    /// The proof is of another kind than the room's proof system.
    #[error("proof of another kind than the room uses")]
    WrongKind,
    /// The output deck has another size than the input.
    #[error("output deck has {got} cards, expected {expected}")]
    DeckSize {
        /// Input size.
        expected: usize,
        /// Output size.
        got: usize,
    },
    /// An opening's permutation or re-randomizers have the wrong length, or it is not a
    /// permutation.
    #[error("malformed opening")]
    MalformedOpening,
    /// A re-randomizer is not a canonical scalar.
    #[error("non-canonical scalar")]
    NonCanonicalScalar,
    /// The proof does not verify.
    #[error("shuffle proof does not verify")]
    BadProof,
}

/// What a shuffle proof is about: `output` is a shuffle of `input` under `key`, by `seat`
/// in hand `hand` of room `room` with seats `seats`.
#[derive(Clone, Copy, Debug)]
pub struct ShuffleStatement<'a> {
    /// Room id.
    pub room: [u8; 32],
    /// Hand number.
    pub hand: u32,
    /// The shuffling seat.
    pub seat: Seat,
    /// Seats in the hand.
    pub seats: &'a SeatSet,
    /// The hand's joint key.
    pub key: &'a PublicKey,
    /// Deck before the shuffle.
    pub input: &'a EncryptedDeck,
    /// Deck after the shuffle.
    pub output: &'a EncryptedDeck,
}

/// A secret shuffle: `output_i = input_{permutation[i]} ⊕ Z(rerandomizers[i])`. Wiped on
/// drop; never serialized or printed.
pub struct ShuffleWitness {
    permutation: Vec<u16>,
    rerandomizers: Vec<Scalar>,
}

impl ShuffleWitness {
    /// The shuffle of an `n`-card deck expanded from a secret 32-byte seed (see the expansion
    /// format in `CONTEXT.md`).
    pub fn from_seed(seed: &[u8; 32], n: usize) -> Self {
        let (permutation, rerandomizers) = expand(seed, n);
        ShuffleWitness {
            permutation,
            rerandomizers,
        }
    }

    /// Applies the shuffle to `input` under `key`.
    pub fn apply(&self, key: &PublicKey, input: &EncryptedDeck) -> EncryptedDeck {
        let table = RistrettoBasepointTable::create(key.point());
        let cards = self
            .permutation
            .iter()
            .zip(&self.rerandomizers)
            .map(|(&p, r)| rerandomize(&input.ciphertexts()[usize::from(p)], r, &table))
            .collect();
        input.with_cards(cards)
    }

    fn len(&self) -> usize {
        self.permutation.len()
    }

    #[cfg(test)]
    pub(crate) fn permutation(&self) -> &[u16] {
        &self.permutation
    }
}

impl Drop for ShuffleWitness {
    fn drop(&mut self) {
        self.permutation.zeroize();
        self.rerandomizers.zeroize();
    }
}

impl fmt::Debug for ShuffleWitness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShuffleWitness(..)")
    }
}

/// A shuffle proof system. Implementations must bind the whole [`ShuffleStatement`] and their
/// own parameters into the proof, and give the same proof and verdict with any
/// [`Executor`].
pub trait ShuffleProofSystem {
    /// The proof.
    type Proof;

    /// Proves that `witness` turns `statement.input` into `statement.output`, running
    /// independent work through `executor`. `randomness` must be fresh and secret.
    fn prove_with(
        &self,
        statement: &ShuffleStatement<'_>,
        witness: &ShuffleWitness,
        randomness: &[u8; 32],
        executor: &dyn Executor,
    ) -> Self::Proof;

    /// Checks a proof against `statement`, running independent work through `executor`.
    fn verify_with(
        &self,
        statement: &ShuffleStatement<'_>,
        proof: &Self::Proof,
        executor: &dyn Executor,
    ) -> Result<(), ShuffleError>;

    /// [`prove_with`](Self::prove_with) on the calling thread ([`Sequential`]).
    fn prove(
        &self,
        statement: &ShuffleStatement<'_>,
        witness: &ShuffleWitness,
        randomness: &[u8; 32],
    ) -> Self::Proof {
        self.prove_with(statement, witness, randomness, &Sequential)
    }

    /// [`verify_with`](Self::verify_with) on the calling thread ([`Sequential`]).
    fn verify(
        &self,
        statement: &ShuffleStatement<'_>,
        proof: &Self::Proof,
    ) -> Result<(), ShuffleError> {
        self.verify_with(statement, proof, &Sequential)
    }
}

/// The cut-and-choose proof system with a fixed, validated number of rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct CutAndChoose {
    rounds: u16,
}

impl CutAndChoose {
    /// `rounds` rounds (`2^-rounds` soundness); must be within `MIN_ROUNDS..=MAX_ROUNDS`.
    pub fn new(rounds: u16) -> Result<Self, ShuffleError> {
        if (MIN_ROUNDS..=MAX_ROUNDS).contains(&rounds) {
            Ok(CutAndChoose { rounds })
        } else {
            Err(ShuffleError::Rounds(rounds))
        }
    }

    /// Number of rounds.
    pub fn rounds(&self) -> u16 {
        self.rounds
    }

    /// Below the floor, to demonstrate grinding in tests only.
    #[cfg(test)]
    pub(crate) fn unchecked(rounds: u16) -> Self {
        CutAndChoose { rounds }
    }
}

impl Default for CutAndChoose {
    fn default() -> Self {
        CutAndChoose {
            rounds: DEFAULT_ROUNDS,
        }
    }
}

impl TryFrom<u16> for CutAndChoose {
    type Error = ShuffleError;

    fn try_from(rounds: u16) -> Result<Self, ShuffleError> {
        CutAndChoose::new(rounds)
    }
}

impl From<CutAndChoose> for u16 {
    fn from(c: CutAndChoose) -> u16 {
        c.rounds
    }
}

/// A cut-and-choose proof: one opening per round. The opening's kind is the answered
/// challenge bit (`Seed` = 0, `Link` = 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutAndChooseProof {
    /// Round count (must equal the room's).
    pub rounds: u16,
    /// One opening per round, in order.
    pub openings: Vec<Opening>,
}

/// How one round's commitment `F_j` is opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Opening {
    /// Challenge 0: the seed of the shuffle `D → F_j`.
    Seed([u8; 32]),
    /// Challenge 1: `F_j,i = E_{permutation[i]} ⊕ Z(rerandomizers[i])`.
    Link {
        /// Indices into the output deck `E`.
        permutation: Vec<u16>,
        /// Canonical little-endian scalars.
        rerandomizers: Vec<[u8; 32]>,
    },
}

impl ShuffleProofSystem for CutAndChoose {
    type Proof = CutAndChooseProof;

    fn prove_with(
        &self,
        statement: &ShuffleStatement<'_>,
        witness: &ShuffleWitness,
        randomness: &[u8; 32],
        executor: &dyn Executor,
    ) -> CutAndChooseProof {
        let n = witness.len();
        let rounds = usize::from(self.rounds);
        let table = RistrettoBasepointTable::create(statement.key.point());
        let mut seeds = vec![0u8; 32 * rounds];
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"rng", b"shuffle round seeds");
        t.append_message(b"randomness", randomness);
        t.append_message(b"input", &statement.input.commitment());
        t.append_message(b"output", &statement.output.commitment());
        t.challenge_bytes(b"seeds", &mut seeds);

        let mut transcript = statement_transcript(statement, self.rounds);
        let round_seeds = seeds.as_chunks::<32>().0;
        let committed = map(executor, rounds, |j| {
            let round = ShuffleWitness::from_seed(&round_seeds[j], n);
            let f = round
                .permutation
                .iter()
                .zip(&round.rerandomizers)
                .flat_map(|(&p, r)| {
                    rerandomize(&statement.input.ciphertexts()[usize::from(p)], r, &table)
                        .to_bytes()
                })
                .collect::<Vec<u8>>();
            (round, f)
        });
        let mut round_secrets = Vec::with_capacity(rounds);
        for (&s, (round, f)) in round_seeds.iter().zip(committed) {
            absorb_round_bytes(&mut transcript, &f);
            round_secrets.push((s, round));
        }
        seeds.zeroize();
        let bits = challenge_bits(&mut transcript, self.rounds);

        let mut inverse = vec![0u16; n];
        for (out, &inp) in witness.permutation.iter().enumerate() {
            inverse[usize::from(inp)] = out as u16;
        }
        let openings = round_secrets
            .into_iter()
            .zip(bits)
            .map(|((seed, round), bit)| {
                if !bit {
                    return Opening::Seed(seed);
                }
                let permutation: Vec<u16> = round
                    .permutation
                    .iter()
                    .map(|&s| inverse[usize::from(s)])
                    .collect();
                let rerandomizers = permutation
                    .iter()
                    .zip(&round.rerandomizers)
                    .map(|(&p, tau)| (tau - witness.rerandomizers[usize::from(p)]).to_bytes())
                    .collect();
                Opening::Link {
                    permutation,
                    rerandomizers,
                }
            })
            .collect();
        inverse.zeroize();
        CutAndChooseProof {
            rounds: self.rounds,
            openings,
        }
    }

    fn verify_with(
        &self,
        statement: &ShuffleStatement<'_>,
        proof: &CutAndChooseProof,
        executor: &dyn Executor,
    ) -> Result<(), ShuffleError> {
        if proof.rounds != self.rounds {
            return Err(ShuffleError::RoundsMismatch {
                expected: self.rounds,
                got: proof.rounds,
            });
        }
        let n = statement.input.len();
        if statement.output.len() != n {
            return Err(ShuffleError::DeckSize {
                expected: n,
                got: statement.output.len(),
            });
        }
        if proof.openings.len() != usize::from(self.rounds) {
            return Err(ShuffleError::MalformedOpening);
        }
        let table = RistrettoBasepointTable::create(statement.key.point());
        let mut transcript = statement_transcript(statement, self.rounds);
        // The first malformed round (in round order) is the error, as if run in order.
        let rounds = map(executor, proof.openings.len(), |j| {
            recompute_round(statement, &proof.openings[j], &table, n)
        });
        for f in rounds {
            absorb_round_bytes(&mut transcript, &f?);
        }
        let bits = challenge_bits(&mut transcript, self.rounds);
        let answered = proof
            .openings
            .iter()
            .map(|o| matches!(o, Opening::Link { .. }));
        if bits.into_iter().eq(answered) {
            Ok(())
        } else {
            Err(ShuffleError::BadProof)
        }
    }
}

/// One round's commitment `F_j`, recomputed from its opening, as transcript bytes.
fn recompute_round(
    statement: &ShuffleStatement<'_>,
    opening: &Opening,
    table: &RistrettoBasepointTable,
    n: usize,
) -> Result<Vec<u8>, ShuffleError> {
    match opening {
        Opening::Seed(seed) => {
            let round = ShuffleWitness::from_seed(seed, n);
            Ok(round
                .permutation
                .iter()
                .zip(&round.rerandomizers)
                .flat_map(|(&p, r)| {
                    rerandomize(&statement.input.ciphertexts()[usize::from(p)], r, table).to_bytes()
                })
                .collect())
        }
        Opening::Link {
            permutation,
            rerandomizers,
        } => {
            check_permutation(permutation, n)?;
            if rerandomizers.len() != n {
                return Err(ShuffleError::MalformedOpening);
            }
            let mut f = Vec::with_capacity(n * 64);
            for (&p, bytes) in permutation.iter().zip(rerandomizers) {
                let r: Option<Scalar> = Scalar::from_canonical_bytes(*bytes).into();
                let r = r.ok_or(ShuffleError::NonCanonicalScalar)?;
                let c = rerandomize(&statement.output.ciphertexts()[usize::from(p)], &r, table);
                f.extend_from_slice(&c.to_bytes());
            }
            Ok(f)
        }
    }
}

/// Which shuffle proof system a room uses, with its parameters. Every peer of a room must use
/// the same one; a proof of another kind or parameters is rejected. Append-only: Bayer–Groth
/// will be added as a new variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ShuffleProofConfig {
    /// [`CutAndChoose`] with its rounds.
    CutAndChoose(CutAndChoose),
}

impl ShuffleProofConfig {
    /// Cut-and-choose with `rounds` rounds (validated).
    pub fn cut_and_choose(rounds: u16) -> Result<Self, ShuffleError> {
        CutAndChoose::new(rounds).map(ShuffleProofConfig::CutAndChoose)
    }

    /// Proves a shuffle with the configured system, on the calling thread.
    pub fn prove(
        &self,
        statement: &ShuffleStatement<'_>,
        witness: &ShuffleWitness,
        randomness: &[u8; 32],
    ) -> ShuffleProof {
        self.prove_with(statement, witness, randomness, &Sequential)
    }

    /// Proves a shuffle with the configured system, running its rounds through `executor`
    /// (the proof is the same with any executor).
    pub fn prove_with(
        &self,
        statement: &ShuffleStatement<'_>,
        witness: &ShuffleWitness,
        randomness: &[u8; 32],
        executor: &dyn Executor,
    ) -> ShuffleProof {
        match self {
            ShuffleProofConfig::CutAndChoose(c) => {
                ShuffleProof::CutAndChoose(c.prove_with(statement, witness, randomness, executor))
            }
        }
    }

    /// Verifies a shuffle proof with the configured system, on the calling thread.
    pub fn verify(
        &self,
        statement: &ShuffleStatement<'_>,
        proof: &ShuffleProof,
    ) -> Result<(), ShuffleError> {
        self.verify_with(statement, proof, &Sequential)
    }

    /// Verifies a shuffle proof with the configured system, running its rounds through
    /// `executor` (the verdict is the same with any executor).
    pub fn verify_with(
        &self,
        statement: &ShuffleStatement<'_>,
        proof: &ShuffleProof,
        executor: &dyn Executor,
    ) -> Result<(), ShuffleError> {
        match (self, proof) {
            (ShuffleProofConfig::CutAndChoose(c), ShuffleProof::CutAndChoose(p)) => {
                c.verify_with(statement, p, executor)
            }
        }
    }
}

/// The room's rounds ([`HandSetup::shuffle_rounds`](cipher_cards_dealer::HandSetup)) as a
/// cut-and-choose configuration; the bounds are the same, so this cannot fail.
impl From<ShuffleRounds> for ShuffleProofConfig {
    fn from(rounds: ShuffleRounds) -> Self {
        ShuffleProofConfig::CutAndChoose(CutAndChoose {
            rounds: rounds.get(),
        })
    }
}

impl Default for ShuffleProofConfig {
    fn default() -> Self {
        ShuffleProofConfig::CutAndChoose(CutAndChoose::default())
    }
}

/// A shuffle proof on the wire, tagged by proof system. Variant order is part of the wire
/// format (append-only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShuffleProof {
    /// A [`CutAndChoose`] proof.
    CutAndChoose(CutAndChooseProof),
}

/// `c ⊕ Z(r) = (c1 + r·G, c2 + r·PK)`, with `PK`'s precomputed table.
pub(crate) fn rerandomize(c: &Ciphertext, r: &Scalar, key: &RistrettoBasepointTable) -> Ciphertext {
    let c1: RistrettoPoint = c.c1() + RistrettoPoint::mul_base(r);
    let c2: RistrettoPoint = c.c2() + key * r;
    Ciphertext::from_points(c1, c2)
}

/// Expands a seed into a permutation of `0..n` (Fisher–Yates over 16-byte draws reduced mod
/// `i + 1`; bias below `2^-120`) and `n` re-randomizers (64 bytes each, reduced mod ℓ).
pub(crate) fn expand(seed: &[u8; 32], n: usize) -> (Vec<u16>, Vec<Scalar>) {
    let mut t = Transcript::new(TRANSCRIPT_LABEL);
    t.append_message(b"expand", b"shuffle");
    t.append_message(b"seed", seed);
    t.append_u64(b"cards", n as u64);
    let mut draws = vec![0u8; 16 * n];
    t.challenge_bytes(b"permutation", &mut draws);
    let mut permutation: Vec<u16> = (0..n).map(|i| i as u16).collect();
    for i in (1..n).rev() {
        let mut d = [0u8; 16];
        d.copy_from_slice(&draws[16 * i..16 * i + 16]);
        let j = (u128::from_le_bytes(d) % (i as u128 + 1)) as usize;
        permutation.swap(i, j);
    }
    draws.zeroize();
    let mut wide = vec![0u8; 64 * n];
    t.challenge_bytes(b"rerandomizers", &mut wide);
    let rerandomizers = wide
        .as_chunks::<64>()
        .0
        .iter()
        .map(Scalar::from_bytes_mod_order_wide)
        .collect();
    wide.zeroize();
    (permutation, rerandomizers)
}

fn check_permutation(permutation: &[u16], n: usize) -> Result<(), ShuffleError> {
    if permutation.len() != n {
        return Err(ShuffleError::MalformedOpening);
    }
    let mut seen = vec![false; n];
    for &p in permutation {
        match seen.get_mut(usize::from(p)) {
            Some(s) if !*s => *s = true,
            _ => return Err(ShuffleError::MalformedOpening),
        }
    }
    Ok(())
}

/// The proof transcript up to the round commitments.
pub(crate) fn statement_transcript(s: &ShuffleStatement<'_>, rounds: u16) -> Transcript {
    let mut t = Transcript::new(TRANSCRIPT_LABEL);
    t.append_message(b"proof", b"shuffle cut-and-choose");
    t.append_message(b"room", &s.room);
    t.append_u64(b"hand", u64::from(s.hand));
    t.append_u64(b"seat", u64::from(s.seat.index()));
    let seats: Vec<u8> = s.seats.iter().map(|s| s.index()).collect();
    t.append_message(b"seats", &seats);
    t.append_u64(b"rounds", u64::from(rounds));
    t.append_message(b"joint", &s.key.to_bytes());
    t.append_message(b"input", &s.input.commitment());
    t.append_message(b"output", &s.output.commitment());
    t
}

#[cfg(test)]
pub(crate) fn absorb_round(t: &mut Transcript, f: &[Ciphertext]) {
    let bytes: Vec<u8> = f.iter().flat_map(|c| c.to_bytes()).collect();
    absorb_round_bytes(t, &bytes);
}

/// [`absorb_round`] with the round's ciphertexts already encoded.
fn absorb_round_bytes(t: &mut Transcript, f: &[u8]) {
    t.append_message(b"F", f);
}

/// `rounds` challenge bits, least significant bit of byte 0 first.
pub(crate) fn challenge_bits(t: &mut Transcript, rounds: u16) -> Vec<bool> {
    let rounds = usize::from(rounds);
    let mut bytes = vec![0u8; rounds.div_ceil(8)];
    t.challenge_bytes(b"challenge", &mut bytes);
    (0..rounds)
        .map(|j| (bytes[j / 8] >> (j % 8)) & 1 == 1)
        .collect()
}
