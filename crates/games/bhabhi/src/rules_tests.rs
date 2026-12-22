use super::*;
use cipher_cards_core::{DealTarget, GamePlugin};

use Rank::*;
use Suit::*;

/// Unshuffled deck: slot `i` holds the canonical card `i` (slot 0 = 2♣, slot 51 = A♠).
fn card(slot: SlotId) -> Card {
    DeckSpec::SINGLE.card_at(slot).unwrap()
}

fn slot(rank: Rank, suit: Suit) -> SlotId {
    SlotId(u16::from(Card::new(rank, suit).index()))
}

fn own(s: &BhabhiState, seat: Seat) -> PrivateHand {
    s.hand(seat).map(|slot| (slot, card(slot))).collect()
}

fn hand(seats: u8, opts: BhabhiOptions) -> BhabhiState {
    Bhabhi
        .new_hand(&opts, &SeatSet::first_n(seats), &CoinBalances::default())
        .unwrap()
}

/// A one-pack game whose seats hold exactly these cards (the rest are out of play).
fn table(last_card: LastCard, hands: &[&[(Rank, Suit)]]) -> BhabhiState {
    let opts = BhabhiOptions {
        last_card,
        ..Default::default()
    };
    let mut s = hand(u8::try_from(hands.len()).unwrap(), opts);
    s.held = hands
        .iter()
        .enumerate()
        .map(|(i, cards)| {
            let slots = cards.iter().map(|&(r, su)| slot(r, su)).collect();
            (Seat(u8::try_from(i).unwrap()), slots)
        })
        .collect();
    s
}

/// Picks candidate `index` for a pending waste-pile draw and hands it to `on_reveal`.
fn pick_waste(s: &mut BhabhiState, index: usize) -> Vec<Effect> {
    assert!(matches!(s.phase, Phase::Pick { .. }), "no pick pending");
    let slot = s.pickable()[index];
    let cards: Revealed = [(slot, s.waste[&slot])].into_iter().collect();
    Bhabhi.on_reveal(s, &cards).unwrap()
}

/// Settles any pending waste-pile draw with its middle candidate.
fn settle_pick(s: &mut BhabhiState) {
    if matches!(s.phase, Phase::Pick { .. }) {
        let middle = s.pickable().len() / 2;
        pick_waste(s, middle);
    }
}

/// Applies `action` and, if it asks for a reveal, turns the card up.
fn go(s: &mut BhabhiState, seat: Seat, action: BhabhiAction) -> Vec<Effect> {
    let effects = Bhabhi.apply(s, seat, &action).unwrap();
    match effects.as_slice() {
        [Effect::Reveal(slots)] => {
            let cards: Revealed = slots.iter().map(|&sl| (sl, card(sl))).collect();
            Bhabhi.on_reveal(s, &cards).unwrap()
        }
        _ => effects,
    }
}

fn play(s: &mut BhabhiState, seat: u8, rank: Rank, suit: Suit) -> Vec<Effect> {
    let action = BhabhiAction::Play(slot(rank, suit));
    let seat = Seat(seat);
    assert!(
        Bhabhi
            .legal_actions(s, seat, &own(s, seat))
            .contains(&action),
        "{action:?} not offered to {seat:?}"
    );
    go(s, seat, action)
}

fn plays(cards: &[(Rank, Suit)]) -> Vec<BhabhiAction> {
    cards
        .iter()
        .map(|&(r, su)| BhabhiAction::Play(slot(r, su)))
        .collect()
}

#[test]
fn meta_and_sources() {
    let meta = Bhabhi.meta();
    assert_eq!(meta.id().as_str(), "bhabhi");
    assert_eq!(meta.name(), "Bhabhi");
    assert_eq!((meta.min_players(), meta.max_players()), (3, 10));
    assert!(!meta.uses_coins());
    assert_eq!(meta.shuffle_rounds(), ShuffleRounds::MIN);
    assert_eq!(meta.sources().len(), 3);
    assert!(meta
        .sources()
        .iter()
        .all(|s| s.url().starts_with("https://") && !s.note().is_empty()));
    assert_eq!(Bhabhi::plugin().meta(), meta);
}

#[test]
fn rules_doc_cites_every_source() {
    let doc = include_str!("../../../../docs/games/bhabhi.md");
    for source in Bhabhi.meta().sources() {
        assert!(
            doc.contains(&format!("[{}]({})", source.title(), source.url())),
            "docs/games/bhabhi.md does not link {}",
            source.url()
        );
    }
}

#[test]
fn options_round_trip_and_one_pack_is_dealt() {
    for last_card in [LastCard::Waste, LastCard::DrawNext, LastCard::GetAway] {
        let opts = BhabhiOptions {
            last_card,
            ..Default::default()
        };
        let bytes = opts.to_bytes().unwrap();
        assert_eq!(postcard::from_bytes::<BhabhiOptions>(&bytes).unwrap(), opts);
        assert_eq!(Bhabhi.deck(&hand(10, opts)), DeckSpec::SINGLE);
    }
    assert_eq!(BhabhiOptions::default().last_card, LastCard::Waste);
    assert!(matches!(
        Bhabhi.new_hand(
            &BhabhiOptions::default(),
            &SeatSet::first_n(1),
            &CoinBalances::default()
        ),
        Err(RuleError::InvalidOptions(_))
    ));
}

#[test]
fn whole_deck_is_dealt_round_robin_face_down() {
    let s = hand(3, BhabhiOptions::default());
    let plan = Bhabhi.deal_plan(&s);
    assert_eq!(plan.len(), 52);
    for (i, step) in plan.iter().enumerate() {
        assert_eq!(step.slot, SlotId(u16::try_from(i).unwrap()));
        assert_eq!(
            step.to,
            DealTarget::Seat(Seat(u8::try_from(i % 3).unwrap()))
        );
    }
    let sizes: Vec<usize> = (0..3).map(|i| s.hand_len(Seat(i))).collect();
    assert_eq!(sizes, [18, 17, 17]);
    assert_eq!(s.phase, Phase::Open);
    assert_eq!(
        Bhabhi.deal_plan(&hand(10, BhabhiOptions::default())).len(),
        52
    );
}

#[test]
fn only_the_ace_of_spades_opens() {
    let mut s = hand(3, BhabhiOptions::default());
    // Slot 51 (A♠) went to seat 0.
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(0), &own(&s, Seat(0))),
        [BhabhiAction::Play(SlotId(51))]
    );
    for seat in [Seat(1), Seat(2)] {
        assert!(Bhabhi.legal_actions(&s, seat, &own(&s, seat)).is_empty());
    }
    let v = Bhabhi.view(&s, Seat(1), &own(&s, Seat(1)));
    assert_eq!((v.turn, v.step, v.opening), (None, Step::Open, true));

    // A false opening is shown, stays in the hand and cannot be tried again.
    assert_eq!(go(&mut s, Seat(1), BhabhiAction::Play(SlotId(1))), []);
    assert_eq!(s.phase, Phase::Open);
    assert_eq!(s.known.get(&SlotId(1)), Some(&card(SlotId(1))));
    assert_eq!(s.hand_len(Seat(1)), 17);
    assert!(matches!(
        Bhabhi.apply(&mut s, Seat(1), &BhabhiAction::Play(SlotId(1))),
        Err(RuleError::IllegalAction(_))
    ));
    for bad in [BhabhiAction::Play(SlotId(0)), BhabhiAction::Draw(SlotId(1))] {
        assert!(matches!(
            Bhabhi.apply(&mut s, Seat(1), &bad),
            Err(RuleError::IllegalAction(_))
        ));
    }
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(9), &BhabhiAction::Play(SlotId(0))),
        Err(RuleError::UnknownSeat(Seat(9)))
    );

    // The A♠ is turned up and the next seat follows.
    let effects = Bhabhi
        .apply(&mut s, Seat(0), &BhabhiAction::Play(SlotId(51)))
        .unwrap();
    assert_eq!(effects, [Effect::Reveal(vec![SlotId(51)])]);
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(1), &BhabhiAction::Play(SlotId(4))),
        Err(RuleError::IllegalAction("waiting for the dealer".into()))
    );
    assert_eq!(
        Bhabhi.view(&s, Seat(1), &own(&s, Seat(1))).step,
        Step::Dealing
    );
    let wrong: Revealed = [(SlotId(4), card(SlotId(4)))].into_iter().collect();
    assert_eq!(
        Bhabhi.on_reveal(&mut s.clone(), &wrong),
        Err(RuleError::MissingCard(SlotId(51)))
    );
    let right: Revealed = [(SlotId(51), OPENER)].into_iter().collect();
    assert_eq!(Bhabhi.on_reveal(&mut s, &right), Ok(vec![]));
    assert_eq!(s.phase, Phase::Follow(Seat(1)));
    assert_eq!(
        Bhabhi.on_reveal(&mut s, &right),
        Err(RuleError::UnexpectedReveal)
    );
}

#[test]
fn a_small_game_from_the_opening_to_the_loser() {
    let mut s = table(
        LastCard::DrawNext,
        &[
            &[(Ace, Spades), (Two, Clubs), (King, Hearts)],
            &[(Five, Spades), (Three, Clubs), (Four, Diamonds)],
            &[(Nine, Diamonds), (Seven, Clubs), (Queen, Hearts)],
        ],
    );
    play(&mut s, 0, Ace, Spades);
    // Seat 1 must follow spades; seat 2 has none and may play anything.
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(1), &own(&s, Seat(1))),
        plays(&[(Five, Spades)])
    );
    play(&mut s, 1, Five, Spades);
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(2), &own(&s, Seat(2))).len(),
        3
    );
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Play(slot(Two, Clubs))),
        Err(RuleError::NotYourTurn(Seat(0)))
    );
    // Off suit in the first trick does not stop it: it goes to the waste pile.
    play(&mut s, 2, Nine, Diamonds);
    let last = s.last_trick.clone().unwrap();
    assert_eq!(last.end, TrickEnd::Opening);
    assert_eq!(last.cards.len(), 3);
    assert_eq!((s.waste.len(), s.tricks), (3, 1));
    assert_eq!(s.phase, Phase::Lead(Seat(0)));
    assert_eq!(s.voids[&Seat(2)], [Spades].into_iter().collect());

    // A clean trick goes to the waste pile; the highest card leads.
    play(&mut s, 0, Two, Clubs);
    play(&mut s, 1, Three, Clubs);
    let v = Bhabhi.view(&s, Seat(2), &own(&s, Seat(2)));
    assert_eq!(
        (v.led, v.highest, v.turn),
        (Some(Clubs), Some(Seat(1)), Some(Seat(2)))
    );
    play(&mut s, 2, Seven, Clubs);
    assert_eq!(s.last_trick.as_ref().unwrap().end, TrickEnd::Discarded);
    assert_eq!(s.phase, Phase::Lead(Seat(2)));
    assert_eq!(s.waste.len(), 6);

    // Seat 2 leads its last card, seat 0 follows with its last, seat 1 plays a thulla with
    // its last: seat 0 (K♥) picks up. Seats 1 and 2 got away; seat 0 lost.
    play(&mut s, 2, Queen, Hearts);
    play(&mut s, 0, King, Hearts);
    let effects = play(&mut s, 1, Four, Diamonds);
    assert_eq!(effects, [Effect::HandOver { game_over: true }]);
    assert_eq!(
        s.last_trick.as_ref().unwrap().end,
        TrickEnd::PickedUp {
            by: Seat(0),
            thulla: Seat(1)
        }
    );
    let v = Bhabhi.public_view(&s).unwrap();
    assert_eq!(v.loser, Some(Seat(0)));
    assert_eq!(v.step, Step::Over);
    assert_eq!(v.away, [Seat(1), Seat(2)]);
    assert_eq!(v.known_held[&Seat(0)].len(), 3);
    assert_eq!(v.hand_sizes[&Seat(0)], 3);
    assert!(Bhabhi
        .legal_actions(&s, Seat(0), &own(&s, Seat(0)))
        .is_empty());
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Play(slot(King, Hearts))),
        Err(RuleError::HandOver)
    );
}

#[test]
fn a_thulla_stops_the_trick_and_the_highest_picks_up() {
    let mut s = table(
        LastCard::DrawNext,
        &[
            &[(Ace, Spades), (Two, Clubs), (Two, Hearts)],
            &[(Five, Spades), (Ten, Clubs), (Three, Hearts)],
            &[(Six, Spades), (Four, Diamonds), (Four, Hearts)],
            &[(Seven, Spades), (Jack, Clubs), (Five, Hearts)],
        ],
    );
    for (seat, rank) in [(0, Ace), (1, Five), (2, Six), (3, Seven)] {
        play(&mut s, seat, rank, Spades);
    }
    play(&mut s, 0, Two, Clubs);
    play(&mut s, 1, Ten, Clubs);
    // Seat 2 has no club: a thulla. Seat 3 does not play; seat 1 (10♣) picks up.
    play(&mut s, 2, Four, Diamonds);
    assert_eq!(s.phase, Phase::Lead(Seat(1)));
    assert_eq!(s.hand_len(Seat(1)), 4);
    assert_eq!(s.hand_len(Seat(3)), 2);
    // The picked-up cards are public, the picker's own private card is not.
    let v3 = Bhabhi.view(&s, Seat(3), &own(&s, Seat(3)));
    assert_eq!(v3.known_held[&Seat(1)].len(), 3);
    assert!(!v3.hand.contains_key(&slot(Three, Hearts)));
    assert_eq!(v3.voids[&Seat(2)], [Clubs].into_iter().collect());
    // Seat 1 now holds both clubs it picked up and may lead them.
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(1), &own(&s, Seat(1))).len(),
        4
    );
    // A known card is played without a reveal.
    assert_eq!(
        Bhabhi
            .apply(&mut s, Seat(1), &BhabhiAction::Play(slot(Two, Clubs)))
            .unwrap(),
        []
    );
    assert_eq!(s.phase, Phase::Follow(Seat(2)));
}

#[test]
fn playing_a_suit_you_showed_you_lack_is_a_revoke() {
    let mut s = table(
        LastCard::DrawNext,
        &[
            &[(Ace, Spades), (Two, Clubs), (Three, Clubs)],
            &[(Five, Spades), (Four, Clubs), (Five, Clubs)],
            &[(Six, Spades), (Nine, Diamonds), (Seven, Clubs)],
        ],
    );
    play(&mut s, 0, Ace, Spades);
    play(&mut s, 1, Five, Spades);
    // A cheating client claims no spade (the hand is hidden, so this is accepted)...
    go(&mut s, Seat(2), BhabhiAction::Play(slot(Nine, Diamonds)));
    play(&mut s, 0, Two, Clubs);
    play(&mut s, 1, Four, Clubs);
    // ...and later plays one: it picks up the trick and leads.
    go(&mut s, Seat(2), BhabhiAction::Play(slot(Six, Spades)));
    assert_eq!(
        s.last_trick.as_ref().unwrap().end,
        TrickEnd::Revoke { by: Seat(2) }
    );
    assert_eq!(s.phase, Phase::Lead(Seat(2)));
    assert_eq!(s.hand_len(Seat(2)), 4);
    assert!(!s.voids[&Seat(2)].contains(&Spades));
}

/// Seat 0's last card (A♣) wins a clean trick while seats 1 and 2 hold cards.
fn last_card_wins(last_card: LastCard, one: &[(Rank, Suit)]) -> BhabhiState {
    let mut s = table(
        last_card,
        &[
            &[(Ace, Spades), (Ace, Clubs)],
            &[&[(Five, Spades), (Two, Clubs)], one].concat(),
            &[
                (Six, Spades),
                (Three, Clubs),
                (Four, Diamonds),
                (Ten, Hearts),
            ],
        ],
    );
    for (seat, rank) in [(0, Ace), (1, Five), (2, Six)] {
        play(&mut s, seat, rank, Spades);
    }
    play(&mut s, 0, Ace, Clubs);
    play(&mut s, 1, Two, Clubs);
    play(&mut s, 2, Three, Clubs);
    s
}

#[test]
fn the_last_card_winning_a_clean_trick_draws_from_the_next_player() {
    let mut s = last_card_wins(LastCard::DrawNext, &[(Three, Diamonds), (Jack, Hearts)]);
    assert_eq!(
        s.phase,
        Phase::Draw {
            seat: Seat(0),
            from: Seat(1)
        }
    );
    let v = Bhabhi.public_view(&s).unwrap();
    assert_eq!(
        (v.turn, v.step),
        (Some(Seat(0)), Step::Draw { from: Seat(1) })
    );
    assert!(v.away.is_empty());
    let draws = Bhabhi.legal_actions(&s, Seat(0), &PrivateHand::new());
    assert_eq!(
        draws,
        [
            BhabhiAction::Draw(slot(Three, Diamonds)),
            BhabhiAction::Draw(slot(Jack, Hearts))
        ]
    );
    assert!(Bhabhi.apply(&mut s, Seat(1), &draws[0]).is_err());
    assert!(matches!(
        Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Draw(slot(Four, Diamonds))),
        Err(RuleError::IllegalAction(_))
    ));
    // The drawn 3♦ leads; seat 1 must follow with nothing (it holds J♥ only): a thulla, so
    // seat 0 picks up its drawn card and the J♥.
    go(&mut s, Seat(0), draws[0].clone());
    let v = Bhabhi.public_view(&s).unwrap();
    assert!(v.drawn_lead);
    assert_eq!(v.trick[0].seat, Seat(0));
    assert_eq!(v.turn, Some(Seat(1)));
    play(&mut s, 1, Jack, Hearts);
    assert_eq!(
        s.last_trick.as_ref().unwrap().end,
        TrickEnd::PickedUp {
            by: Seat(0),
            thulla: Seat(1)
        }
    );
    assert!(!s.drawn);
    assert_eq!(s.away, [Seat(1)]);
    assert_eq!(s.phase, Phase::Lead(Seat(0)));
}

#[test]
fn a_draw_takes_only_unknown_cards_while_there_are_any() {
    let mut s = last_card_wins(LastCard::DrawNext, &[(Three, Diamonds), (Jack, Hearts)]);
    s.known.insert(slot(Jack, Hearts), card(slot(Jack, Hearts)));
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(0), &PrivateHand::new()),
        [BhabhiAction::Draw(slot(Three, Diamonds))]
    );
    assert!(Bhabhi
        .apply(
            &mut s.clone(),
            Seat(0),
            &BhabhiAction::Draw(slot(Jack, Hearts))
        )
        .is_err());
    s.known
        .insert(slot(Three, Diamonds), card(slot(Three, Diamonds)));
    assert_eq!(
        Bhabhi.legal_actions(&s, Seat(0), &PrivateHand::new()).len(),
        2
    );
    // A known card is drawn without a reveal.
    assert_eq!(
        Bhabhi
            .apply(&mut s, Seat(0), &BhabhiAction::Draw(slot(Jack, Hearts)))
            .unwrap(),
        []
    );
    assert_eq!(s.phase, Phase::Follow(Seat(1)));
}

#[test]
fn drawing_the_last_card_of_the_next_player_lets_them_get_away() {
    let mut s = last_card_wins(LastCard::DrawNext, &[(Three, Diamonds)]);
    go(&mut s, Seat(0), BhabhiAction::Draw(slot(Three, Diamonds)));
    assert_eq!(s.away, [Seat(1)]);
    // Seat 2 follows with a higher diamond and leads; seat 0 got away.
    play(&mut s, 2, Four, Diamonds);
    assert_eq!(s.away, [Seat(1), Seat(0)]);
    assert_eq!(s.phase, Phase::Over { loser: Seat(2) });
}

#[test]
fn the_last_card_winning_a_clean_trick_draws_from_the_waste_pile() {
    let mut s = last_card_wins(LastCard::Waste, &[(Three, Diamonds), (Jack, Hearts)]);
    // The opening trick is in the waste pile; the clubs trick just won is not a candidate.
    let opening = vec![slot(Five, Spades), slot(Six, Spades), slot(Ace, Spades)];
    assert_eq!(s.waste.len(), 6);
    assert_eq!(s.pickable(), opening);
    assert_eq!(s.phase, Phase::Pick { seat: Seat(0) });
    let v = Bhabhi.public_view(&s).unwrap();
    assert_eq!((v.turn, v.step), (None, Step::Dealing));
    for seat in (0..3).map(Seat) {
        assert!(Bhabhi.legal_actions(&s, seat, &own(&s, seat)).is_empty());
    }
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Draw(slot(Three, Diamonds))),
        Err(RuleError::IllegalAction("waiting for the dealer".into()))
    );

    // Only one candidate, with the card the waste pile shows, is accepted.
    let one = |sl: SlotId, c: Card| -> Revealed { [(sl, c)].into_iter().collect() };
    let five = slot(Five, Spades);
    for bad in [
        one(slot(Ace, Clubs), card(slot(Ace, Clubs))),
        one(five, card(slot(Six, Spades))),
        [
            (five, card(five)),
            (slot(Six, Spades), card(slot(Six, Spades))),
        ]
        .into_iter()
        .collect(),
        Revealed::new(),
    ] {
        assert_eq!(
            Bhabhi.on_reveal(&mut s.clone(), &bad),
            Err(RuleError::UnexpectedReveal)
        );
    }

    // The 5♠ leads as a drawn card; seat 1 has no spade: a thulla, seat 0 picks up.
    assert_eq!(pick_waste(&mut s, 0), []);
    assert_eq!(s.waste.len(), 5);
    let v = Bhabhi.public_view(&s).unwrap();
    assert!(v.drawn_lead);
    assert_eq!(
        v.trick,
        [Played {
            seat: Seat(0),
            slot: five,
            card: card(five)
        }]
    );
    assert_eq!((v.turn, v.waste), (Some(Seat(1)), 5));
    play(&mut s, 1, Jack, Hearts);
    assert_eq!(
        s.last_trick.as_ref().unwrap().end,
        TrickEnd::PickedUp {
            by: Seat(0),
            thulla: Seat(1)
        }
    );
    assert_eq!(s.phase, Phase::Lead(Seat(0)));
    assert_eq!(s.hand_len(Seat(0)), 2);
    assert!(s.away.is_empty());
}

#[test]
fn with_nothing_to_pick_the_waste_draw_takes_from_the_next_player() {
    // Seat 0's A♠ is its only card and wins the opening trick, the whole waste pile.
    let mut s = table(
        LastCard::Waste,
        &[
            &[(Ace, Spades)],
            &[(Five, Spades), (Two, Clubs)],
            &[(Six, Spades), (Three, Clubs)],
        ],
    );
    for (seat, rank) in [(0, Ace), (1, Five), (2, Six)] {
        play(&mut s, seat, rank, Spades);
    }
    assert!(s.pickable().is_empty());
    assert_eq!(
        s.phase,
        Phase::Draw {
            seat: Seat(0),
            from: Seat(1)
        }
    );
}

#[test]
fn two_players_a_thulla_on_a_lead_from_the_waste_pile_loses() {
    let mut s = table(
        LastCard::Waste,
        &[
            &[(Ace, Spades), (Ace, Clubs)],
            &[
                (Five, Spades),
                (Two, Clubs),
                (Jack, Hearts),
                (Queen, Hearts),
            ],
        ],
    );
    play(&mut s, 0, Ace, Spades);
    play(&mut s, 1, Five, Spades);
    play(&mut s, 0, Ace, Clubs);
    play(&mut s, 1, Two, Clubs);
    // The candidates are the opening spades; seat 1 has none left.
    pick_waste(&mut s, 0);
    let effects = play(&mut s, 1, Jack, Hearts);
    assert_eq!(effects, [Effect::HandOver { game_over: true }]);
    assert_eq!(s.phase, Phase::Over { loser: Seat(0) });
}

#[test]
fn getting_away_with_the_last_card_while_two_others_are_in() {
    let s = last_card_wins(LastCard::GetAway, &[(Three, Diamonds)]);
    assert_eq!(s.away, [Seat(0)]);
    assert_eq!(s.phase, Phase::Lead(Seat(1)));
}

#[test]
fn getting_away_with_one_other_player_left_draws_from_the_waste_pile() {
    let mut s = table(
        LastCard::GetAway,
        &[
            &[(Ace, Spades), (Ace, Clubs)],
            &[(Five, Spades), (Two, Clubs), (Three, Diamonds)],
            &[(Six, Spades)],
        ],
    );
    for (seat, rank) in [(0, Ace), (1, Five), (2, Six)] {
        play(&mut s, seat, rank, Spades);
    }
    assert_eq!(s.away, [Seat(2)]);
    play(&mut s, 0, Ace, Clubs);
    let effects = play(&mut s, 1, Two, Clubs);
    let opening = vec![slot(Five, Spades), slot(Six, Spades), slot(Ace, Spades)];
    assert_eq!(effects, [Effect::Pick(opening)]);
    assert_eq!(s.phase, Phase::Pick { seat: Seat(0) });
}

#[test]
fn two_players_a_thulla_on_a_drawn_lead_loses() {
    let mut s = table(
        LastCard::DrawNext,
        &[
            &[(Ace, Spades), (Ace, Clubs)],
            &[
                (Five, Spades),
                (Two, Clubs),
                (Three, Diamonds),
                (Jack, Hearts),
                (Queen, Hearts),
            ],
        ],
    );
    play(&mut s, 0, Ace, Spades);
    play(&mut s, 1, Five, Spades);
    play(&mut s, 0, Ace, Clubs);
    play(&mut s, 1, Two, Clubs);
    go(&mut s, Seat(0), BhabhiAction::Draw(slot(Three, Diamonds)));
    let effects = play(&mut s, 1, Jack, Hearts);
    assert_eq!(effects, [Effect::HandOver { game_over: true }]);
    assert_eq!(s.phase, Phase::Over { loser: Seat(0) });
    // Seat 1 still holds cards but is safe.
    assert_eq!(s.hand_len(Seat(1)), 1);
    assert_eq!(s.away, [Seat(1)]);
}

#[test]
fn two_players_a_lower_last_card_makes_the_leader_lose() {
    let mut s = table(
        LastCard::DrawNext,
        &[
            &[(Ace, Spades), (King, Clubs), (Ace, Hearts)],
            &[(Five, Spades), (Two, Clubs)],
        ],
    );
    play(&mut s, 0, Ace, Spades);
    play(&mut s, 1, Five, Spades);
    play(&mut s, 0, King, Clubs);
    play(&mut s, 1, Two, Clubs);
    assert_eq!(s.phase, Phase::Over { loser: Seat(0) });
    assert_eq!(s.away, [Seat(1)]);
}

#[test]
fn observers_see_a_seat_view_without_the_hand() {
    let mut s = hand(4, BhabhiOptions::default());
    let check = |s: &BhabhiState| {
        let public = Bhabhi.public_view(s).unwrap();
        assert!(public.hand.is_empty());
        for seat in (0..4).map(Seat) {
            let mut v = Bhabhi.view(s, seat, &own(s, seat));
            assert_eq!(v.hand.len(), s.hand_len(seat));
            // Without its private cards a seat sees only the cards everyone has seen.
            let blind = Bhabhi.view(s, seat, &PrivateHand::new());
            assert_eq!(blind.hand, public.known_held[&seat]);
            v.hand.clear();
            assert_eq!(v, public);
        }
    };
    check(&s);
    // Slot 51 (A♠) is seat 3's; play a few moves with the first legal card.
    for _ in 0..20 {
        let Some(seat) = (0..4)
            .map(Seat)
            .find(|&st| !Bhabhi.legal_actions(&s, st, &own(&s, st)).is_empty())
        else {
            break;
        };
        let action = Bhabhi.legal_actions(&s, seat, &own(&s, seat))[0].clone();
        go(&mut s, seat, action);
        check(&s);
        settle_pick(&mut s);
        check(&s);
    }
    assert!(s.tricks > 1);
}

#[test]
fn actions_round_trip_and_the_same_moves_give_the_same_state() {
    let action = BhabhiAction::Draw(SlotId(7));
    let bytes = action.to_bytes().unwrap();
    assert_eq!(
        postcard::from_bytes::<BhabhiAction>(&bytes).unwrap(),
        action
    );
    let run = || {
        let mut s = hand(5, BhabhiOptions::default());
        for _ in 0..60 {
            let Some((seat, actions)) = (0..5).map(Seat).find_map(|st| {
                let a = Bhabhi.legal_actions(&s, st, &own(&s, st));
                (!a.is_empty()).then_some((st, a))
            }) else {
                break;
            };
            let pick = actions[actions.len() / 2].clone();
            go(&mut s, seat, pick);
            settle_pick(&mut s);
        }
        s
    };
    assert_eq!(run(), run());
}

/// Three players after the opening, seat 0 to lead, with the take option on. Seat 1 holds a
/// card picked up earlier (public) and one nobody has seen; seat 0 showed it lacks hearts.
fn take_table() -> BhabhiState {
    let mut s = table(
        LastCard::Waste,
        &[
            &[(Two, Clubs), (Three, Clubs)],
            &[(King, Hearts), (Four, Diamonds)],
            &[(Five, Clubs), (Six, Spades)],
        ],
    );
    s.opts.take_hand = true;
    s.tricks = 1;
    s.phase = Phase::Lead(Seat(0));
    s.known.insert(slot(King, Hearts), card(slot(King, Hearts)));
    s.voids.insert(Seat(0), [Hearts].into_iter().collect());
    s
}

#[test]
fn the_leader_takes_the_next_hand_and_that_player_gets_away() {
    let mut s = take_table();
    let legal = Bhabhi.legal_actions(&s, Seat(0), &own(&s, Seat(0)));
    assert!(legal.contains(&BhabhiAction::Take));
    // Only the leader may take, and only before leading.
    assert!(!Bhabhi
        .legal_actions(&s, Seat(1), &own(&s, Seat(1)))
        .contains(&BhabhiAction::Take));
    assert_eq!(
        Bhabhi.apply(&mut s.clone(), Seat(1), &BhabhiAction::Take),
        Err(RuleError::NotYourTurn(Seat(1)))
    );
    // The face-down card is handed over privately; the public one just changes hands.
    assert_eq!(
        Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Take),
        Ok(vec![Effect::Transfer(vec![Transfer::new(
            slot(Four, Diamonds),
            Seat(1),
            Seat(0)
        )])])
    );
    assert_eq!(s.hand_len(Seat(0)), 4);
    assert_eq!(s.hand_len(Seat(1)), 0);
    assert_eq!(s.away, [Seat(1)]);
    assert_eq!(s.phase, Phase::Lead(Seat(0)));
    // Its void is forgotten: the hidden cards it took may hold hearts.
    assert!(!s.voids.contains_key(&Seat(0)));
    let view = Bhabhi.public_view(&s).unwrap();
    assert_eq!(
        view.last_take,
        Some(Take {
            by: Seat(0),
            from: Seat(1),
            cards: 2,
            trick: 1
        })
    );
    assert_eq!(view.known_held[&Seat(0)].len(), 1);
    // Two players left: taking would lose at once, so it is not offered, nor a second time.
    let legal = Bhabhi.legal_actions(&s, Seat(0), &own(&s, Seat(0)));
    assert!(!legal.contains(&BhabhiAction::Take));
    assert!(Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Take).is_err());
}

#[test]
fn taking_needs_the_option_the_lead_and_once_per_trick() {
    let mut off = take_table();
    off.opts.take_hand = false;
    assert!(!Bhabhi
        .legal_actions(&off, Seat(0), &own(&off, Seat(0)))
        .contains(&BhabhiAction::Take));
    assert!(Bhabhi
        .apply(&mut off, Seat(0), &BhabhiAction::Take)
        .is_err());

    // Four players: after one take the leader may not take again before the same trick.
    let mut s = table(
        LastCard::Waste,
        &[
            &[(Two, Clubs)],
            &[(Four, Diamonds)],
            &[(Five, Clubs)],
            &[(Six, Spades)],
        ],
    );
    s.opts.take_hand = true;
    s.tricks = 1;
    s.phase = Phase::Lead(Seat(0));
    Bhabhi.apply(&mut s, Seat(0), &BhabhiAction::Take).unwrap();
    assert!(!Bhabhi
        .legal_actions(&s, Seat(0), &own(&s, Seat(0)))
        .contains(&BhabhiAction::Take));
    // Not while following either.
    let mut follow = take_table();
    follow.phase = Phase::Follow(Seat(0));
    assert!(Bhabhi
        .apply(&mut follow, Seat(0), &BhabhiAction::Take)
        .is_err());
}
