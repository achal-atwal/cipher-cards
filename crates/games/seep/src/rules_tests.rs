use super::*;
use cipher_cards_core::{DealTarget, GamePlugin, Rank, Suit};

const H: Suit = Suit::Hearts;
const S: Suit = Suit::Spades;

fn c(rank: Rank, suit: Suit) -> Card {
    Card::new(rank, suit)
}

fn set(slots: &[u16]) -> BTreeSet<SlotId> {
    slots.iter().map(|&s| SlotId(s)).collect()
}

fn hand(seats: u8) -> SeepState {
    Seep.new_hand(
        &SeepOptions::default(),
        &SeatSet::first_n(seats),
        &CoinBalances::default(),
    )
    .unwrap()
}

/// A four-player deal in mid-play: bid made, `loose` on the floor (slots 20, 21, …),
/// nothing else held; `seat` is about to say what its played `card` (slot 50) does.
fn table(loose: &[Card], seat: u8, card: Card) -> SeepState {
    let mut s = hand(4);
    s.bid = Some(9);
    s.plays = 5;
    s.held.values_mut().for_each(BTreeSet::clear);
    s.floor.loose = loose
        .iter()
        .enumerate()
        .map(|(i, &c)| (SlotId(20 + i as u16), c))
        .collect();
    s.phase = Phase::Resolve {
        seat: Seat(seat),
        slot: SlotId(50),
        card,
    };
    s
}

fn house(s: &mut SeepState, value: u8, cards: &[(u16, Card)], cemented: bool, owners: &[u8]) {
    s.floor.houses.insert(
        value,
        House {
            value,
            cards: cards.iter().map(|&(slot, c)| (SlotId(slot), c)).collect(),
            cemented,
            owners: owners.iter().map(|&o| Seat(o)).collect(),
        },
    );
}

fn capture(slots: &[u16]) -> SeepAction {
    SeepAction::Capture { loose: set(slots) }
}

fn build(value: u8, base: &[u16], extra: &[u16]) -> SeepAction {
    SeepAction::Build {
        value,
        base: Base::Loose(set(base)),
        extra: set(extra),
    }
}

fn brk(value: u8, house: u8, extra: &[u16]) -> SeepAction {
    SeepAction::Build {
        value,
        base: Base::Break(house),
        extra: set(extra),
    }
}

fn moves(s: &SeepState) -> Vec<SeepAction> {
    let Phase::Resolve { seat, card, .. } = s.phase else {
        panic!("not resolving");
    };
    s.public_moves(seat, card)
        .into_iter()
        .map(|(a, _)| a)
        .collect()
}

fn ok(s: &mut SeepState, seat: u8, a: &SeepAction) -> Vec<Effect> {
    Seep.apply(s, Seat(seat), a).unwrap()
}

fn rejected(s: &SeepState, seat: u8, a: &SeepAction) {
    let mut copy = s.clone();
    assert!(
        matches!(
            Seep.apply(&mut copy, Seat(seat), a),
            Err(RuleError::IllegalAction(_))
        ),
        "{a:?} was accepted"
    );
}

#[test]
fn meta_and_sources() {
    let meta = Seep.meta();
    assert_eq!(meta.id().as_str(), "seep");
    assert_eq!((meta.min_players(), meta.max_players()), (2, 4));
    assert!(!meta.uses_coins());
    assert_eq!(meta.shuffle_rounds(), ShuffleRounds::MIN);
    assert_eq!(meta.deck(), DeckSpec::SINGLE);
    assert_eq!(meta.sources().len(), 3);
    assert!(meta
        .sources()
        .iter()
        .all(|s| s.url().starts_with("https://") && !s.note().is_empty()));
}

#[test]
fn rules_doc_cites_every_source() {
    let doc = include_str!("../../../../docs/games/seep.md");
    for source in Seep.meta().sources() {
        assert!(
            doc.contains(&format!("[{}]({})", source.title(), source.url())),
            "docs/games/seep.md does not link {}",
            source.url()
        );
    }
}

#[test]
fn options_and_seat_counts() {
    hand(2);
    hand(4);
    let three = Seep.new_hand(
        &SeepOptions::default(),
        &SeatSet::first_n(3),
        &CoinBalances::default(),
    );
    assert!(matches!(three, Err(RuleError::InvalidOptions(_))));
    let zero = SeepOptions {
        target_lead: 0,
        ..SeepOptions::default()
    };
    assert!(matches!(
        Seep.new_hand(&zero, &SeatSet::first_n(4), &CoinBalances::default()),
        Err(RuleError::InvalidOptions(_))
    ));
    let s = hand(4);
    assert_eq!((s.bidder, s.dealer), (Seat(0), Seat(3)));
    assert_eq!(
        [Seat(0), Seat(1), Seat(2), Seat(3)].map(|st| s.team(st)),
        [Team::A, Team::B, Team::A, Team::B]
    );
}

/// The staged deal: four to the bidder, the floor after the bid, the rest after the
/// bidder's first play (and, with two players, the second hands after 24 plays).
#[test]
fn the_deal_comes_in_stages() {
    for seats in [4u8, 2] {
        let mut s = hand(seats);
        let plan = Seep.deal_plan(&s);
        assert_eq!(plan.len(), 4);
        assert!(plan
            .iter()
            .enumerate()
            .all(|(i, st)| st.slot == SlotId(i as u16) && st.to == DealTarget::Seat(Seat(0))));
        assert_eq!(
            ok(&mut s, 0, &SeepAction::Bid(10)),
            [Effect::Deal(
                (4..8).map(|i| DealStep::public(SlotId(i))).collect()
            )]
        );
        assert!(Seep
            .legal_actions(&s, Seat(0), &PrivateHand::new())
            .is_empty());
        let floor: Revealed = [
            (SlotId(4), c(Rank::Two, H)),
            (SlotId(5), c(Rank::Three, H)),
            (SlotId(6), c(Rank::Four, H)),
            (SlotId(7), c(Rank::Five, H)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            Seep.on_reveal(&mut s.clone(), &Revealed::new()),
            Err(RuleError::MissingCard(SlotId(4)))
        );
        Seep.on_reveal(&mut s, &floor).unwrap();
        assert_eq!(s.phase, Phase::Turn(Seat(0)));
        assert_eq!(
            ok(&mut s, 0, &SeepAction::Play(SlotId(0))),
            [Effect::Reveal(vec![SlotId(0)])]
        );
        let ten: Revealed = [(SlotId(0), c(Rank::Ten, H))].into_iter().collect();
        Seep.on_reveal(&mut s, &ten).unwrap();
        // The bid 10 takes 2+3+5, leaving the 4.
        let effects = ok(&mut s, 0, &capture(&[4, 5, 7]));
        let [Effect::Deal(rest)] = &effects[..] else {
            panic!("{effects:?}");
        };
        let per_seat = |st: u8| {
            rest.iter()
                .filter(|d| d.to == DealTarget::Seat(Seat(st)))
                .count()
        };
        assert_eq!(per_seat(0), 8);
        assert!((1..seats).all(|st| per_seat(st) == 12));
        assert_eq!(s.hand(Seat(0)).count(), 11);
        assert_eq!(s.phase, Phase::Turn(Seat(1)));
        assert_eq!(s.next_slot, if seats == 4 { 52 } else { 28 });
    }
}

#[test]
fn two_players_get_second_hands_after_24_plays() {
    let mut s = hand(2);
    s.bid = Some(9);
    s.next_slot = 28;
    s.plays = HALF - 1;
    s.held.values_mut().for_each(BTreeSet::clear);
    s.phase = Phase::Resolve {
        seat: Seat(1),
        slot: SlotId(27),
        card: c(Rank::Ace, S),
    };
    let effects = ok(&mut s, 1, &SeepAction::Throw);
    let [Effect::Deal(second)] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(second.len(), 24);
    assert_eq!(s.hand(Seat(0)).count(), 12);
    assert_eq!(s.hand(Seat(1)).count(), 12);
    // Loose cards stay on the floor across the second deal.
    assert_eq!(s.floor.loose.len(), 1);
    assert_eq!(s.phase, Phase::Turn(Seat(0)));
}

#[test]
fn bids_and_throw_ins() {
    let s = hand(4);
    let own: PrivateHand = [
        (SlotId(0), c(Rank::Nine, H)),
        (SlotId(1), c(Rank::Ten, H)),
        (SlotId(2), c(Rank::Nine, S)),
        (SlotId(3), c(Rank::Four, H)),
    ]
    .into_iter()
    .collect();
    // Pagat example 1: 9, 10, 9, 4 may bid 9 or 10.
    assert_eq!(
        Seep.legal_actions(&s, Seat(0), &own),
        [SeepAction::Bid(9), SeepAction::Bid(10)]
    );
    assert!(Seep
        .legal_actions(&s, Seat(1), &PrivateHand::new())
        .is_empty());
    assert_eq!(
        Seep.apply(&mut s.clone(), Seat(1), &SeepAction::Bid(9)),
        Err(RuleError::NotYourTurn(Seat(1)))
    );
    rejected(&s, 0, &SeepAction::Bid(8));
    rejected(&s, 0, &SeepAction::Play(SlotId(0)));

    // Pagat example 2: 7, 6, 8, 2 cannot bid: the cards are shown and redealt.
    let low = [Rank::Seven, Rank::Six, Rank::Eight, Rank::Two];
    let own: PrivateHand = (0..4)
        .map(|i| (SlotId(i), c(low[usize::from(i)], H)))
        .collect();
    assert_eq!(Seep.legal_actions(&s, Seat(0), &own), [SeepAction::ThrowIn]);
    let mut thrown = s.clone();
    assert_eq!(
        ok(&mut thrown, 0, &SeepAction::ThrowIn),
        [Effect::Reveal((0..4).map(SlotId).collect())]
    );
    let shown: Revealed = own.iter().collect();
    assert_eq!(
        Seep.on_reveal(&mut thrown, &shown),
        Ok(vec![Effect::HandOver { game_over: false }])
    );
    assert_eq!(thrown.phase, Phase::Redeal);
    assert_eq!(
        Seep.apply(&mut thrown, Seat(0), &SeepAction::Bid(9)),
        Err(RuleError::HandOver)
    );

    // A false throw-in shows the cards and the bidder must still bid one of them.
    let mut liar = s.clone();
    ok(&mut liar, 0, &SeepAction::ThrowIn);
    let cards: Revealed = [
        (SlotId(0), c(Rank::King, H)),
        (SlotId(1), c(Rank::Two, H)),
        (SlotId(2), c(Rank::Three, H)),
        (SlotId(3), c(Rank::Four, H)),
    ]
    .into_iter()
    .collect();
    assert_eq!(Seep.on_reveal(&mut liar, &cards), Ok(vec![]));
    assert_eq!(liar.phase, Phase::Bid);
    assert_eq!(
        Seep.legal_actions(&liar, Seat(0), &PrivateHand::new()),
        [SeepAction::Bid(13)]
    );
    rejected(&liar, 0, &SeepAction::Bid(12));
    rejected(&liar, 0, &SeepAction::ThrowIn);
    ok(&mut liar, 0, &SeepAction::Bid(13));
    // A shown card needs no reveal when played.
    let floor: Revealed = (4..8).map(|i| (SlotId(i), c(Rank::Ace, H))).collect();
    Seep.on_reveal(&mut liar, &floor).unwrap();
    assert_eq!(ok(&mut liar, 0, &SeepAction::Play(SlotId(0))), []);
    assert!(matches!(liar.phase, Phase::Resolve { .. }));
}

/// Pagat: bid 11 with 2♠ 9♠ J K on the floor; the jack must take the 2, the 9 and the jack.
#[test]
fn captures_take_every_matching_set() {
    let floor = [
        c(Rank::Two, S),
        c(Rank::Nine, S),
        c(Rank::Jack, H),
        c(Rank::King, H),
    ];
    let mut s = table(&floor, 0, c(Rank::Jack, S));
    s.plays = 0;
    s.bid = Some(11);
    let caps: Vec<_> = moves(&s)
        .into_iter()
        .filter(|a| matches!(a, SeepAction::Capture { .. }))
        .collect();
    assert_eq!(caps, [capture(&[20, 21, 22])]);
    rejected(&s, 0, &capture(&[20, 21]));
    rejected(&s, 0, &SeepAction::Throw);
    rejected(&s, 0, &capture(&[20, 21, 22, 23]));
    let effects = ok(&mut s, 0, &capture(&[20, 21, 22]));
    assert_eq!(
        effects.len(),
        1,
        "the rest of the deal follows the first play"
    );
    assert_eq!(s.captured[0].len(), 4);
    assert_eq!(s.floor.loose.len(), 1);
    assert_eq!(s.last_capture, Some(Seat(0)));

    // 2, 3, 5, 6 and a jack: 2+3+6 or 5+6.
    let floor = [
        c(Rank::Two, H),
        c(Rank::Three, H),
        c(Rank::Five, H),
        c(Rank::Six, H),
    ];
    let s = table(&floor, 1, c(Rank::Jack, H));
    let caps: Vec<_> = moves(&s)
        .into_iter()
        .filter(|a| matches!(a, SeepAction::Capture { .. }))
        .collect();
    assert_eq!(caps, [capture(&[20, 21, 23]), capture(&[22, 23])]);

    // A jack-house with loose 2, 4, 6, 9: the jack takes the house with the 2 and the 9.
    let floor = [
        c(Rank::Two, H),
        c(Rank::Four, H),
        c(Rank::Six, H),
        c(Rank::Nine, H),
    ];
    let mut s = table(&floor, 1, c(Rank::Jack, H));
    house(
        &mut s,
        11,
        &[(30, c(Rank::Seven, H)), (31, c(Rank::Four, S))],
        false,
        &[2],
    );
    rejected(&s, 1, &capture(&[]));
    rejected(&s, 1, &capture(&[21, 22]));
    ok(&mut s, 1, &capture(&[20, 23]));
    assert_eq!(s.captured[1].len(), 5);
    assert!(s.floor.houses.is_empty());

    // A house is never part of a set: a queen does not take a 9-house and a 3.
    let mut s = table(&[c(Rank::Three, H)], 2, c(Rank::Queen, H));
    house(
        &mut s,
        9,
        &[(30, c(Rank::Five, H)), (31, c(Rank::Four, H))],
        false,
        &[1],
    );
    rejected(&s, 2, &capture(&[20]));
    assert!(moves(&s).contains(&SeepAction::Throw));
}

#[test]
fn a_card_that_cannot_capture_is_thrown() {
    let mut s = table(&[c(Rank::Five, H), c(Rank::King, H)], 1, c(Rank::Three, H));
    assert!(moves(&s).contains(&SeepAction::Throw));
    rejected(&s, 1, &capture(&[]));
    ok(&mut s, 1, &SeepAction::Throw);
    assert_eq!(s.floor.loose.len(), 3);
    assert_eq!(s.phase, Phase::Turn(Seat(2)));
    assert!(s.last_move.as_ref().unwrap().captured.is_empty());
}

#[test]
fn houses_are_built_owned_and_auto_cemented() {
    // Pagat: loose 2, 3, 5 and a 6 played makes a jack-house from 6+2+3 or 6+5.
    let floor = [c(Rank::Two, H), c(Rank::Three, H), c(Rank::Five, H)];
    let s = table(&floor, 0, c(Rank::Six, H));
    let builds: Vec<_> = moves(&s)
        .into_iter()
        .filter(|a| matches!(a, SeepAction::Build { value: 11, .. }))
        .collect();
    assert_eq!(builds, [build(11, &[20, 21], &[]), build(11, &[22], &[])]);
    let mut built = s.clone();
    ok(&mut built, 0, &build(11, &[22], &[]));
    let h = &built.floor.houses[&11];
    assert!(!h.cemented && h.cards.len() == 2);
    assert_eq!(h.owners, [Seat(0)].into_iter().collect());

    // Pagat: loose 4, 3 and Q with a 5 played: 5+4+3 makes 12 and the loose queen joins.
    let floor = [c(Rank::Four, H), c(Rank::Three, H), c(Rank::Queen, H)];
    let mut s = table(&floor, 0, c(Rank::Five, H));
    rejected(&s, 0, &build(12, &[20, 21], &[]));
    ok(&mut s, 0, &build(12, &[20, 21], &[22]));
    assert!(s.floor.houses[&12].cemented && s.floor.loose.is_empty());

    // Loose 8 and 4 join a new queen-house the same way.
    let floor = [
        c(Rank::Four, H),
        c(Rank::Three, H),
        c(Rank::Eight, H),
        c(Rank::Four, S),
    ];
    let s = table(&floor, 0, c(Rank::Five, H));
    rejected(&s, 0, &build(12, &[20, 21], &[]));
    assert!(moves(&s).contains(&build(12, &[20, 21], &[22, 23])));

    // Two nines in hand and a loose 9: play one on it for a cemented 9-house.
    let mut s = table(&[c(Rank::Nine, H)], 0, c(Rank::Nine, S));
    rejected(&s, 0, &build(9, &[], &[]));
    ok(&mut s, 0, &build(9, &[], &[20]));
    assert!(s.floor.houses[&9].cemented);

    // A house of 8 or less does not exist, nor one below the played card.
    let s = table(&[c(Rank::Two, H)], 0, c(Rank::Six, H));
    rejected(&s, 0, &build(8, &[20], &[]));
    rejected(&s, 0, &build(5, &[], &[]));
}

#[test]
fn breaking_houses() {
    // Pagat: a 2 on a jack-house makes the player's own king-house.
    let mut s = table(&[], 0, c(Rank::Two, H));
    house(
        &mut s,
        11,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Five, H))],
        false,
        &[1],
    );
    assert!(moves(&s).contains(&brk(13, 11, &[])));
    let mut broken = s.clone();
    ok(&mut broken, 0, &brk(13, 11, &[]));
    let h = &broken.floor.houses[&13];
    assert!(!h.cemented && h.cards.len() == 3);
    assert_eq!(h.owners, [Seat(0)].into_iter().collect());
    assert!(!broken.floor.houses.contains_key(&11));

    // Not your own house, not a cemented one, and only to the sum.
    let mut own = s.clone();
    own.floor.houses.get_mut(&11).unwrap().owners = [Seat(0)].into_iter().collect();
    rejected(&own, 0, &brk(13, 11, &[]));
    let mut cemented = s.clone();
    cemented.floor.houses.get_mut(&11).unwrap().cemented = true;
    rejected(&cemented, 0, &brk(13, 11, &[]));
    rejected(&s, 0, &brk(12, 11, &[]));

    // A loose card cannot help break: a 9-house, a loose 2 and an ace in hand make 10, not J.
    let mut s = table(&[c(Rank::Two, H)], 0, c(Rank::Ace, H));
    house(
        &mut s,
        9,
        &[(30, c(Rank::Five, H)), (31, c(Rank::Four, H))],
        false,
        &[1],
    );
    assert!(moves(&s).contains(&brk(10, 9, &[])));
    rejected(
        &s,
        0,
        &SeepAction::Build {
            value: 11,
            base: Base::Break(9),
            extra: set(&[20]),
        },
    );

    // Pagat: break a 9-house with an ace and the loose 6 and 4 cement the new 10-house.
    let mut s = table(&[c(Rank::Six, H), c(Rank::Four, H)], 0, c(Rank::Ace, H));
    house(
        &mut s,
        9,
        &[(30, c(Rank::Five, H)), (31, c(Rank::Four, S))],
        false,
        &[1],
    );
    rejected(&s, 0, &brk(10, 9, &[]));
    ok(&mut s, 0, &brk(10, 9, &[20, 21]));
    assert!(s.floor.houses[&10].cemented);
}

#[test]
fn cementing_and_adding_to_houses() {
    // Cement a partner's jack-house with a jack: the partner stays the only owner.
    let mut s = table(&[], 0, c(Rank::Jack, H));
    house(
        &mut s,
        11,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Five, H))],
        false,
        &[2],
    );
    ok(&mut s, 0, &build(11, &[], &[]));
    let h = &s.floor.houses[&11];
    assert!(h.cemented);
    assert_eq!(h.owners, [Seat(2)].into_iter().collect());

    // A 10-house and a loose 7: a 3 on the 7 joins the house, cementing it. An opponent
    // doing so becomes a second owner.
    let mut s = table(&[c(Rank::Seven, H)], 1, c(Rank::Three, H));
    house(
        &mut s,
        10,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Four, H))],
        false,
        &[0],
    );
    ok(&mut s, 1, &build(10, &[20], &[]));
    let h = &s.floor.houses[&10];
    assert!(h.cemented && h.cards.len() == 4);
    assert_eq!(h.owners, [Seat(0), Seat(1)].into_iter().collect());

    // Pagat: a queen-house and a 9-house; a 3 breaks the 9 into the queen-house.
    let mut s = table(&[], 0, c(Rank::Three, H));
    house(
        &mut s,
        12,
        &[(30, c(Rank::Seven, H)), (31, c(Rank::Five, H))],
        false,
        &[2],
    );
    house(
        &mut s,
        9,
        &[(32, c(Rank::Five, S)), (33, c(Rank::Four, S))],
        false,
        &[1],
    );
    ok(&mut s, 0, &brk(12, 9, &[]));
    assert_eq!(s.floor.houses.len(), 1);
    let h = &s.floor.houses[&12];
    assert!(h.cemented && h.cards.len() == 5);
    assert_eq!(h.owners, [Seat(2)].into_iter().collect());

    // Adding loose sets while cementing is optional, but a loose card of the value is not.
    let floor = [c(Rank::Eight, H), c(Rank::Three, H), c(Rank::Jack, S)];
    let mut s = table(&floor, 0, c(Rank::Jack, H));
    house(
        &mut s,
        11,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Five, H))],
        false,
        &[0],
    );
    rejected(&s, 0, &build(11, &[], &[]));
    assert!(moves(&s).contains(&build(11, &[], &[22])));
    assert!(moves(&s).contains(&build(11, &[], &[20, 21, 22])));
}

#[test]
fn limited_houses_allow_two() {
    let mut s = table(&[c(Rank::Five, H)], 0, c(Rank::Four, H));
    house(
        &mut s,
        11,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Five, S))],
        false,
        &[1],
    );
    house(
        &mut s,
        13,
        &[(32, c(Rank::Six, S)), (33, c(Rank::Seven, S))],
        false,
        &[1],
    );
    assert!(moves(&s).contains(&build(9, &[20], &[])));
    s.opts.limited_houses = true;
    rejected(&s, 0, &build(9, &[20], &[]));
}

#[test]
fn owners_keep_a_card_of_their_house() {
    // Seat 0 owns a 10-house and holds one 10 and a 3; a 7 is loose.
    let mut s = table(&[c(Rank::Seven, H)], 0, c(Rank::Ace, H));
    house(
        &mut s,
        10,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Four, H))],
        false,
        &[0],
    );
    s.phase = Phase::Turn(Seat(0));
    s.held.insert(Seat(0), set(&[40, 41]));
    let own: PrivateHand = [
        (SlotId(40), c(Rank::Ten, S)),
        (SlotId(41), c(Rank::Three, S)),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        Seep.legal_actions(&s, Seat(0), &own),
        [SeepAction::Play(SlotId(40)), SeepAction::Play(SlotId(41))]
    );
    // The 3 may cement the house with the 7, since the 10 stays in hand.
    let mut three = s.clone();
    ok(&mut three, 0, &SeepAction::Play(SlotId(41)));
    let card: Revealed = [(SlotId(41), c(Rank::Three, S))].into_iter().collect();
    Seep.on_reveal(&mut three, &card).unwrap();
    let legal = Seep.legal_actions(&three, Seat(0), &own);
    assert_eq!(legal, [build(10, &[20], &[]), SeepAction::Throw]);
    // The last 10 must take the house: cementing it would leave no 10 in hand.
    ok(&mut s, 0, &SeepAction::Play(SlotId(40)));
    let card: Revealed = [(SlotId(40), c(Rank::Ten, S))].into_iter().collect();
    Seep.on_reveal(&mut s, &card).unwrap();
    assert!(moves(&s).contains(&build(10, &[], &[])));
    assert_eq!(Seep.legal_actions(&s, Seat(0), &own), [capture(&[])]);
    // Making a new house needs a card of its value too: a 6 does not make a jack-house for
    // a seat without a jack.
    let mut t = table(&[c(Rank::Five, H)], 0, c(Rank::Six, H));
    t.held.insert(Seat(0), set(&[42]));
    let own: PrivateHand = [(SlotId(42), c(Rank::Two, S))].into_iter().collect();
    assert_eq!(Seep.legal_actions(&t, Seat(0), &own), [SeepAction::Throw]);
    // ...but the shared rules accept it (only the end of the deal can prove the cheat).
    assert!(moves(&t).contains(&build(11, &[20], &[])));
}

#[test]
fn sweeps_score_50_25_and_0() {
    let mut s = table(&[c(Rank::Four, H), c(Rank::Five, S)], 1, c(Rank::Nine, H));
    ok(&mut s, 1, &capture(&[20, 21]));
    assert_eq!(
        s.sweeps[1],
        [Sweep {
            seat: Seat(1),
            play: 5,
            points: 50
        }]
    );
    assert_eq!(s.last_move.as_ref().unwrap().sweep, Some(50));
    // On the first play (the bid card) a sweep scores 25.
    let mut s = table(&[c(Rank::Four, H), c(Rank::Five, S)], 0, c(Rank::Nine, H));
    s.plays = 0;
    ok(&mut s, 0, &capture(&[20, 21]));
    assert_eq!(s.sweeps[0][0].points, 25);
    let mut variant = table(&[c(Rank::Four, H), c(Rank::Five, S)], 0, c(Rank::Nine, H));
    variant.plays = 0;
    variant.opts.scoring = Scoring::CardMajority;
    ok(&mut variant, 0, &capture(&[20, 21]));
    assert_eq!(variant.sweeps[0][0].points, 50);
    // On the last play it scores nothing, and the deal ends.
    let mut s = table(&[c(Rank::Four, H), c(Rank::Five, S)], 3, c(Rank::Nine, H));
    s.plays = PLAYS - 1;
    assert_eq!(
        ok(&mut s, 3, &capture(&[20, 21])),
        [Effect::HandOver { game_over: true }]
    );
    assert_eq!(s.sweeps[1][0].points, 0);
    assert_eq!(s.phase, Phase::Over);
}

#[test]
fn the_end_gives_left_over_cards_to_the_last_capture_and_scores() {
    // The last card, a 3, takes nothing and is thrown. A queen-house is still on the floor:
    // its owner (seat 2) did not keep a queen, so it goes to the other side.
    let mut s = table(&[c(Rank::Ace, S), c(Rank::King, S)], 2, c(Rank::Three, H));
    s.plays = PLAYS - 1;
    s.last_capture = Some(Seat(1));
    let ten_d = c(Rank::Ten, Suit::Diamonds);
    house(
        &mut s,
        12,
        &[(30, c(Rank::Queen, S)), (31, ten_d)],
        false,
        &[2],
    );
    let effects = ok(&mut s, 2, &SeepAction::Throw);
    assert_eq!(effects, [Effect::HandOver { game_over: true }]);
    let r = s.result.clone().unwrap();
    // Loose A♠, K♠ and the thrown 3 go to seat 1's side (B), and so does the forfeited house.
    assert_eq!(r.captured[1].len(), 5);
    assert_eq!(r.forfeited_houses, [12]);
    assert_eq!(r.card_points[1], 1 + 13 + 12 + 6);
    assert_eq!(r.totals, [0, 32]);
    assert!(r.unclaimed.is_empty());
    // Side A scored under 9: an instant baazi for B.
    assert_eq!(r.baazi, Some(Team::B));
    assert_eq!(r.after.baazis, [0, 1]);
    let view = Seep.view(&s, Seat(0), &PrivateHand::new());
    assert_eq!(view.step, Step::Over);
    assert_eq!(view.result, Some(r));
}

#[test]
fn observers_see_every_seats_public_state_and_no_hand() {
    let mut s = table(&[c(Rank::Five, H), c(Rank::Four, S)], 1, c(Rank::Nine, S));
    house(
        &mut s,
        9,
        &[(30, c(Rank::Six, H)), (31, c(Rank::Three, S))],
        false,
        &[2],
    );
    for (i, seat) in (0..4).map(Seat).enumerate() {
        let slots = (0..3).map(|k| SlotId(60 + 3 * i as u16 + k));
        s.held.insert(seat, slots.collect());
    }
    let public = Seep.public_view(&s).unwrap();
    assert!(public.hand.is_empty());
    assert_eq!(public.team, None);
    assert_eq!(public.floor, s.floor);
    assert!(public.hand_sizes.values().all(|&n| n == 3));
    // Exactly each seat's view without its hand and side: nothing private is added.
    for seat in (0..4).map(Seat) {
        let own: PrivateHand = s.held[&seat]
            .iter()
            .map(|&slot| (slot, c(Rank::King, H)))
            .collect();
        let mut v = Seep.view(&s, seat, &own);
        assert_eq!(v.hand.len(), 3);
        assert!(v.team.is_some());
        v.hand.clear();
        v.team = None;
        assert_eq!(v, public);
    }
}

#[test]
fn turn_and_phase_checks() {
    let s = table(&[c(Rank::Five, H)], 1, c(Rank::Three, H));
    assert_eq!(
        Seep.apply(&mut s.clone(), Seat(2), &SeepAction::Throw),
        Err(RuleError::NotYourTurn(Seat(2)))
    );
    assert_eq!(
        Seep.apply(&mut s.clone(), Seat(9), &SeepAction::Throw),
        Err(RuleError::UnknownSeat(Seat(9)))
    );
    rejected(&s, 1, &SeepAction::Play(SlotId(1)));
    rejected(&s, 1, &SeepAction::Bid(9));
    let mut t = s.clone();
    t.phase = Phase::Turn(Seat(1));
    t.held.insert(Seat(1), set(&[44]));
    rejected(&t, 1, &SeepAction::Play(SlotId(45)));
    assert_eq!(
        ok(&mut t, 1, &SeepAction::Play(SlotId(44))),
        [Effect::Reveal(vec![SlotId(44)])]
    );
    rejected(&t, 1, &SeepAction::Throw);
    assert_eq!(
        Seep.on_reveal(
            &mut t.clone(),
            &[(SlotId(43), c(Rank::Two, H))].into_iter().collect()
        ),
        Err(RuleError::MissingCard(SlotId(44)))
    );
    assert_eq!(
        Seep.on_reveal(&mut s.clone(), &Revealed::new()),
        Err(RuleError::UnexpectedReveal)
    );
    let v = Seep.view(&t, Seat(1), &PrivateHand::new());
    assert_eq!((v.turn, v.step), (None, Step::Dealing));
}

#[test]
fn the_first_play_must_use_the_bid() {
    // Bid 10; floor 7, 2, K. A 3 played first can only make the 10-house 3+7.
    let floor = [c(Rank::Seven, H), c(Rank::Two, H), c(Rank::King, H)];
    let mut s = table(&floor, 0, c(Rank::Three, H));
    s.plays = 0;
    s.bid = Some(10);
    assert_eq!(moves(&s), [build(10, &[20], &[])]);
    rejected(&s, 0, &SeepAction::Throw);
    rejected(&s, 0, &build(12, &[20, 21], &[]));
    // With no way to use the bid, the card can only be thrown.
    let mut t = table(&[c(Rank::King, H)], 0, c(Rank::Three, H));
    t.plays = 0;
    t.bid = Some(10);
    assert!(moves(&t).is_empty());
    assert_eq!(
        Seep.legal_actions(&t, Seat(0), &PrivateHand::new()),
        [SeepAction::Throw]
    );
    ok(&mut t, 0, &SeepAction::Throw);
    // The bid card itself may be thrown if it takes nothing.
    let mut u = table(&[c(Rank::King, H)], 0, c(Rank::Ten, H));
    u.plays = 0;
    u.bid = Some(10);
    assert!(moves(&u).contains(&SeepAction::Throw));
    ok(&mut u, 0, &SeepAction::Throw);
    ok(&mut s, 0, &build(10, &[20], &[]));
    assert_eq!(s.floor.houses[&10].owners, [Seat(0)].into_iter().collect());
}

#[test]
fn plugin_round_trip_and_deterministic_state() {
    let plugin = Seep::plugin();
    let opts = SeepOptions::default().to_bytes().unwrap();
    let run = || {
        let mut game = plugin.create(&opts).unwrap();
        game.new_hand(&SeatSet::first_n(4), &CoinBalances::default())
            .unwrap();
        assert_eq!(game.deck().unwrap(), DeckSpec::SINGLE);
        game.apply(Seat(0), &SeepAction::Bid(9).to_bytes().unwrap())
            .unwrap();
        let floor: Revealed = (4..8)
            .map(|i| (SlotId(i), DeckSpec::SINGLE.card_at(SlotId(i)).unwrap()))
            .collect();
        game.on_reveal(&floor).unwrap();
        game.state().unwrap()
    };
    assert_eq!(run(), run());
}

/// The deal of `the_end_gives_left_over_cards_to_the_last_capture_and_scores`, with `opts`:
/// side A scores 0 and side B 32.
fn ended(opts: SeepOptions) -> (SeepState, Vec<Effect>) {
    let mut s = table(&[c(Rank::Ace, S), c(Rank::King, S)], 2, c(Rank::Three, H));
    s.opts = opts;
    s.plays = PLAYS - 1;
    s.last_capture = Some(Seat(1));
    house(&mut s, 12, &[(30, c(Rank::Queen, S))], false, &[2]);
    let effects = ok(&mut s, 2, &SeepAction::Throw);
    (s, effects)
}

#[test]
fn the_match_carries_into_the_next_deal() {
    let opts = SeepOptions {
        minimum_points: false,
        ..SeepOptions::default()
    };
    let seats = SeatSet::first_n(4);
    let coins = CoinBalances::default();
    let (s, effects) = ended(opts);
    assert_eq!(effects, [Effect::HandOver { game_over: false }]);
    let r = s.result.clone().unwrap();
    assert_eq!(r.baazi, None);
    // Seat 3 dealt and its side (B) now leads by 26, so the deal passes to seat 0.
    assert_eq!((r.after.lead, r.after.dealer), (-26, Seat(0)));

    let next = Seep.next_hand(&opts, &s, &seats, &coins).unwrap();
    assert_eq!(
        (next.start, next.dealer, next.bidder),
        (r.after, Seat(0), Seat(1))
    );
    assert_eq!(next.last_deal.as_ref(), Some(&r));
    assert_eq!(next.result, None);
    assert_eq!(
        Seep.deal_plan(&next),
        (0..4)
            .map(|i| DealStep::private(SlotId(i), Seat(1)))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        [Seat(0), Seat(1), Seat(2), Seat(3)].map(|st| next.team(st)),
        [Team::A, Team::B, Team::A, Team::B],
        "the sides stay fixed by seat"
    );
    let view = Seep.view(&next, Seat(0), &PrivateHand::new());
    assert_eq!(view.order, [Seat(1), Seat(2), Seat(3), Seat(0)]);
    assert_eq!((view.score, view.last_deal), (r.after, Some(r.clone())));
    // The rest of the deal goes round from the bidder, who already has four cards, and
    // ends with the dealer.
    let steps = next.clone().deal_rounds(3, true);
    assert_eq!(steps[0], DealStep::private(SlotId(8), Seat(2)));
    assert_eq!(steps[steps.len() - 1].to, DealTarget::Seat(Seat(0)));

    // A redeal (or an aborted deal) keeps the match where that deal started.
    let again = Seep.next_hand(&opts, &next, &seats, &coins).unwrap();
    assert_eq!((again.start, again.dealer), (r.after, Seat(0)));
    assert_eq!(again.last_deal, Some(r));

    // Other seats are other sides: the match starts afresh.
    let two = SeatSet::from_iter([Seat(0), Seat(1)]);
    let fresh = Seep.next_hand(&opts, &next, &two, &coins).unwrap();
    assert_eq!(fresh.start, SeepMatch::new(Seat(1)));
    assert_eq!(fresh.last_deal, None);
    assert!(matches!(
        Seep.next_hand(&opts, &next, &SeatSet::first_n(3), &coins),
        Err(RuleError::InvalidOptions(_))
    ));
}

#[test]
fn the_game_ends_when_a_side_has_won_enough_baazis() {
    for baazis in [0, 21] {
        let bad = SeepOptions {
            baazis,
            ..SeepOptions::default()
        };
        assert!(matches!(
            Seep.new_hand(&bad, &SeatSet::first_n(4), &CoinBalances::default()),
            Err(RuleError::InvalidOptions(_))
        ));
    }
    // Side A's 0 points lose a baazi at once; with two to win, the game goes on.
    let two = SeepOptions {
        baazis: 2,
        ..SeepOptions::default()
    };
    let (s, effects) = ended(two);
    assert_eq!(effects, [Effect::HandOver { game_over: false }]);
    let r = s.result.clone().unwrap();
    assert_eq!(
        (r.baazi, r.after.baazis, r.after.lead),
        (Some(Team::B), [0, 1], 0)
    );
    let next = Seep
        .next_hand(&two, &s, &SeatSet::first_n(4), &CoinBalances::default())
        .unwrap();
    assert_eq!(next.start.baazis, [0, 1]);
    // The second baazi ends it.
    let mut s2 = ended(two).0;
    s2.start = next.start;
    s2.result = None;
    s2.phase = Phase::Resolve {
        seat: Seat(2),
        slot: SlotId(50),
        card: c(Rank::Three, H),
    };
    s2.plays = PLAYS - 1;
    s2.floor.loose = [(SlotId(20), c(Rank::Ace, S))].into_iter().collect();
    s2.captured = [BTreeMap::new(), BTreeMap::new()];
    assert_eq!(
        ok(&mut s2, 2, &SeepAction::Throw),
        [Effect::HandOver { game_over: true }]
    );
    assert_eq!(s2.result.unwrap().after.baazis, [0, 2]);
}
