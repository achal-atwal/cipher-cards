use super::*;

fn seats() -> SeatSet {
    SeatSet::first_n(3)
}

fn card(text: &str) -> Card {
    let (rank, suit) = text.split_at(text.len() - 1);
    let rank = match rank {
        "A" => Rank::Ace,
        "K" => Rank::King,
        "Q" => Rank::Queen,
        "J" => Rank::Jack,
        n => Rank::from_value(n.parse().unwrap()).unwrap(),
    };
    let suit = match suit {
        "S" => Suit::Spades,
        "H" => Suit::Hearts,
        "C" => Suit::Clubs,
        "D" => Suit::Diamonds,
        _ => unreachable!(),
    };
    Card::new(rank, suit)
}

/// Plays `slot` for `seat` and turns it up as `face`.
fn play(s: &mut ThreeTwoFiveState, seat: u8, slot: u16, face: &str) -> Vec<Effect> {
    let effects = ThreeTwoFive
        .apply(s, Seat(seat), &ThreeTwoFiveAction::Play(SlotId(slot)))
        .unwrap();
    assert_eq!(effects, [Effect::Reveal(vec![SlotId(slot)])]);
    let cards: Revealed = [(SlotId(slot), card(face))].into_iter().collect();
    ThreeTwoFive.on_reveal(s, &cards).unwrap()
}

/// A first deal (dealer seat 2, so seat 0 holds five) with spades named trump.
fn spades_named(start: Option<MatchScore>) -> ThreeTwoFiveState {
    let mut s = deal(&ThreeTwoFiveOptions::default(), &seats(), start, None).unwrap();
    let effects = ThreeTwoFive
        .apply(&mut s, Seat(0), &ThreeTwoFiveAction::Trump(Suit::Spades))
        .unwrap();
    let [Effect::Deal(rest)] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(rest.len(), 15);
    s
}

#[test]
fn the_pack_is_thirty_cards_with_two_sevens() {
    let cards = DECK.cards();
    assert_eq!(cards.len(), 30);
    assert_eq!(DECK.card_count(), 30);
    let sevens: Vec<Card> = cards
        .iter()
        .copied()
        .filter(|c| c.rank == Rank::Seven)
        .collect();
    assert_eq!(sevens, [card("7H"), card("7S")]);
    assert!(cards.iter().all(|c| c.rank >= Rank::Seven));
    let meta = ThreeTwoFive.meta();
    assert_eq!((meta.min_players(), meta.max_players()), (3, 3));
    assert_eq!(meta.deck(), DECK);
    assert_eq!(meta.sources().len(), 4);
    assert!(!meta.uses_coins());
}

#[test]
fn the_deal_gives_five_each_then_names_trump_then_three_and_two() {
    let s = deal(&ThreeTwoFiveOptions::default(), &seats(), None, None).unwrap();
    assert_eq!(
        s.chairs,
        Chairs {
            five: Seat(0),
            three: Seat(1),
            dealer: Seat(2)
        }
    );
    let plan = ThreeTwoFive.deal_plan(&s);
    assert_eq!(plan.len(), 15);
    assert_eq!(plan[0], DealStep::private(SlotId(0), Seat(0)));
    assert_eq!(plan[5], DealStep::private(SlotId(5), Seat(1)));
    assert_eq!(plan[14], DealStep::private(SlotId(14), Seat(2)));
    let none = PrivateHand::new();
    assert_eq!(ThreeTwoFive.legal_actions(&s, Seat(0), &none).len(), 4);
    assert!(ThreeTwoFive.legal_actions(&s, Seat(1), &none).is_empty());
    let mut s = s;
    assert_eq!(
        ThreeTwoFive.apply(&mut s, Seat(1), &ThreeTwoFiveAction::Trump(Suit::Clubs)),
        Err(RuleError::NotYourTurn(Seat(1)))
    );
    let effects = ThreeTwoFive
        .apply(&mut s, Seat(0), &ThreeTwoFiveAction::Trump(Suit::Clubs))
        .unwrap();
    let [Effect::Deal(rest)] = &effects[..] else {
        panic!("{effects:?}");
    };
    let to = |slots: std::ops::Range<u16>, seat: u8| {
        slots
            .map(|i| DealStep::private(SlotId(i), Seat(seat)))
            .collect::<Vec<_>>()
    };
    let expected: Vec<DealStep> = [
        to(15..18, 0),
        to(18..21, 1),
        to(21..24, 2),
        to(24..26, 0),
        to(26..28, 1),
        to(28..30, 2),
    ]
    .concat();
    assert_eq!(rest, &expected);
    assert!(s.held.values().all(|h| h.len() == 10));
    assert_eq!(s.phase, Phase::Play(Seat(0)));
}

#[test]
fn legal_plays_follow_suit_from_the_own_hand() {
    let mut s = spades_named(None);
    play(&mut s, 0, 0, "KH");
    let own: PrivateHand = [
        (SlotId(5), card("AH")),
        (SlotId(6), card("8C")),
        (SlotId(7), card("9H")),
    ]
    .into_iter()
    .collect();
    let legal = ThreeTwoFive.legal_actions(&s, Seat(1), &own);
    assert_eq!(
        legal,
        [
            ThreeTwoFiveAction::Play(SlotId(5)),
            ThreeTwoFiveAction::Play(SlotId(7))
        ]
    );
    let void: PrivateHand = [(SlotId(6), card("8C"))].into_iter().collect();
    assert_eq!(
        ThreeTwoFive.legal_actions(&s, Seat(1), &void),
        [ThreeTwoFiveAction::Play(SlotId(6))]
    );
    assert!(ThreeTwoFive.legal_actions(&s, Seat(2), &own).is_empty());
}

#[test]
fn the_highest_trump_wins_or_the_highest_of_the_led_suit() {
    let mut s = spades_named(None);
    play(&mut s, 0, 0, "AH");
    play(&mut s, 1, 5, "8S");
    assert_eq!(s.winning(), Some(Seat(1)));
    play(&mut s, 2, 10, "KH");
    let last = s.last_trick.clone().unwrap();
    assert_eq!(last.winner, Seat(1));
    assert_eq!(s.phase, Phase::Play(Seat(1)));
    assert_eq!(s.taken[&Seat(1)], 1);
    // Without a trump, an off-suit ace loses to the led suit.
    play(&mut s, 1, 6, "9D");
    play(&mut s, 2, 11, "AC");
    play(&mut s, 0, 1, "10D");
    assert_eq!(s.last_trick.as_ref().unwrap().winner, Seat(0));
    assert_eq!(s.voids[&Seat(2)], BTreeSet::from([Suit::Diamonds]));
}

fn pull(from: u8, to: u8, cards: u8) -> Pull {
    Pull {
        from: Seat(from),
        to: Seat(to),
        cards,
    }
}

fn act(
    s: &mut ThreeTwoFiveState,
    seat: u8,
    a: ThreeTwoFiveAction,
) -> Result<Vec<Effect>, RuleError> {
    ThreeTwoFive.apply(s, Seat(seat), &a)
}

fn moved(slot: u16, from: u8, to: u8) -> Vec<Effect> {
    vec![Effect::Transfer(vec![Transfer::new(
        SlotId(slot),
        Seat(from),
        Seat(to),
    )])]
}

/// A first deal whose seat 0 pulls `cards` from seat 2 before play.
fn with_pulls(cards: u8) -> ThreeTwoFiveState {
    let mut start = MatchScore::new(&seats(), Seat(2));
    start.pulls = vec![pull(2, 0, cards)];
    spades_named(Some(start))
}

#[test]
fn a_pull_takes_a_card_blind_and_gives_one_back() {
    let mut s = with_pulls(2);
    assert_eq!(s.phase, Phase::Pull);
    let none = PrivateHand::new();
    let blind: Vec<ThreeTwoFiveAction> = s.hand(Seat(2)).map(ThreeTwoFiveAction::Pull).collect();
    assert_eq!(blind.len(), 10);
    assert_eq!(ThreeTwoFive.legal_actions(&s, Seat(0), &none), blind);
    assert!(ThreeTwoFive.legal_actions(&s, Seat(1), &none).is_empty());
    assert_eq!(
        act(&mut s, 1, ThreeTwoFiveAction::Pull(SlotId(10))),
        Err(RuleError::NotYourTurn(Seat(1)))
    );
    assert!(act(&mut s, 0, ThreeTwoFiveAction::Pull(SlotId(5))).is_err());
    assert!(act(&mut s, 0, ThreeTwoFiveAction::Play(SlotId(0))).is_err());

    assert_eq!(
        act(&mut s, 0, ThreeTwoFiveAction::Pull(SlotId(10))),
        Ok(moved(10, 2, 0))
    );
    assert_eq!(s.phase, Phase::Give { pulled: SlotId(10) });
    assert_eq!((s.held[&Seat(0)].len(), s.held[&Seat(2)].len()), (11, 9));
    // Give back from a suit of three or more, never the card just pulled: hearts here.
    let own: PrivateHand = [
        (SlotId(10), card("AH")),
        (SlotId(0), card("8H")),
        (SlotId(1), card("9H")),
        (SlotId(2), card("KS")),
        (SlotId(3), card("QS")),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        ThreeTwoFive.legal_actions(&s, Seat(0), &own),
        [
            ThreeTwoFiveAction::Give(SlotId(0)),
            ThreeTwoFiveAction::Give(SlotId(1))
        ]
    );
    assert!(act(&mut s, 0, ThreeTwoFiveAction::Give(SlotId(10))).is_err());
    assert!(act(&mut s, 0, ThreeTwoFiveAction::Give(SlotId(11))).is_err());
    assert_eq!(
        act(&mut s, 0, ThreeTwoFiveAction::Give(SlotId(0))),
        Ok(moved(0, 0, 2))
    );
    assert_eq!(s.phase, Phase::Pull);
    assert_eq!(s.pulls, [pull(2, 0, 1)]);
    // A card it gave back may be pulled again (knowingly: it only wastes the pull).
    act(&mut s, 0, ThreeTwoFiveAction::Pull(SlotId(0))).unwrap();
    act(&mut s, 0, ThreeTwoFiveAction::Give(SlotId(1))).unwrap();
    assert!(s.pulls.is_empty());
    assert_eq!(s.phase, Phase::Play(Seat(0)));
    assert!(s.held.values().all(|h| h.len() == 10));
    assert_eq!(s.returns.len(), 2);
    assert_eq!(
        (s.returns[1].pulled, s.returns[1].slot, s.returns[1].to),
        (SlotId(0), SlotId(1), Seat(2))
    );
    let view = ThreeTwoFive.public_view(&s).unwrap();
    assert_eq!((view.step, view.turn), (Step::Play, Some(Seat(0))));
}

/// Plays the rest of the deal with legal cards, the cards by slot from `faces`.
fn play_out(s: &mut ThreeTwoFiveState, faces: &BTreeMap<SlotId, Card>) {
    while let Phase::Play(turn) = s.phase {
        let own: PrivateHand = s.hand(turn).map(|slot| (slot, faces[&slot])).collect();
        let Some(ThreeTwoFiveAction::Play(slot)) =
            ThreeTwoFive.legal_actions(s, turn, &own).first().cloned()
        else {
            panic!("no play for {turn}");
        };
        ThreeTwoFive
            .apply(s, turn, &ThreeTwoFiveAction::Play(slot))
            .unwrap();
        let cards: Revealed = [(slot, faces[&slot])].into_iter().collect();
        ThreeTwoFive.on_reveal(s, &cards).unwrap();
    }
}

#[test]
fn a_card_given_back_from_a_short_suit_is_penalized_at_the_end() {
    let faces: BTreeMap<SlotId, Card> = (0..30u16)
        .map(|i| (SlotId(i), DECK.cards()[usize::from(i * 7 % 30)]))
        .collect();
    for legal in [true, false] {
        let mut s = with_pulls(1);
        act(&mut s, 0, ThreeTwoFiveAction::Pull(SlotId(10))).unwrap();
        let hand: Vec<SlotId> = s.hand(Seat(0)).collect();
        let count = |suit: Suit| hand.iter().filter(|h| faces[h].suit == suit).count();
        let give = *hand
            .iter()
            .find(|&&h| h != SlotId(10) && (count(faces[&h].suit) >= 3) == legal)
            .unwrap();
        act(&mut s, 0, ThreeTwoFiveAction::Give(give)).unwrap();
        play_out(&mut s, &faces);
        let result = s.result.clone().unwrap();
        assert_eq!(result.revoke, None);
        let won = |seat: u8| s.taken[&Seat(seat)];
        if legal {
            assert!(result.bad_returns.is_empty());
            assert_eq!(result.tricks, s.taken);
        } else {
            assert_eq!(result.bad_returns, [Seat(0)]);
            assert_eq!(result.tricks[&Seat(0)], 0);
            assert_eq!(result.tricks[&Seat(1)], won(1).max(3));
            assert_eq!(result.tricks[&Seat(2)], won(2).max(2));
        }
    }
}

#[test]
fn a_revoke_ends_the_deal_and_scores_the_revoker_nothing() {
    let mut s = spades_named(None);
    play(&mut s, 0, 0, "AH");
    play(&mut s, 1, 5, "8C");
    play(&mut s, 2, 10, "KH");
    play(&mut s, 0, 1, "9D");
    let effects = play(&mut s, 1, 6, "10H");
    assert_eq!(effects, [Effect::HandOver { game_over: false }]);
    let result = s.result.clone().unwrap();
    assert_eq!(result.revoke, Some(Seat(1)));
    assert_eq!(
        result.tricks,
        BTreeMap::from([(Seat(0), 5), (Seat(1), 0), (Seat(2), 2)])
    );
    assert_eq!(result.after.points[&Seat(0)], 5);
    assert_eq!(result.after.dealer, Seat(0));
    // Nobody went over quota, so nothing is pulled.
    assert!(result.after.pulls.is_empty());
    assert_eq!(
        ThreeTwoFive.apply(&mut s, Seat(0), &ThreeTwoFiveAction::Play(SlotId(2))),
        Err(RuleError::HandOver)
    );
}

#[test]
fn pulls_follow_the_pull_order_of_the_next_deal() {
    let chairs = Chairs {
        five: Seat(0),
        three: Seat(1),
        dealer: Seat(2),
    };
    let tricks = |t: [u8; 3]| -> BTreeMap<Seat, u8> {
        (0..3).map(|i| (Seat(i), t[usize::from(i)])).collect()
    };
    // Next deal: seat 1 holds five, seat 2 three, seat 0 deals. Pullers take from the
    // next dealer first, then the next 3-seat.
    assert_eq!(
        pulls(chairs, &tricks([7, 2, 1])),
        [pull(2, 0, 1), pull(1, 0, 1)]
    );
    // Pullers go next 5-seat first, then the next 3-seat.
    assert_eq!(
        pulls(chairs, &tricks([3, 4, 3])),
        [pull(0, 1, 1), pull(0, 2, 1)]
    );
    assert_eq!(pulls(chairs, &tricks([5, 3, 2])), []);
    assert_eq!(
        pulls(chairs, &tricks([0, 0, 10])),
        [pull(0, 2, 5), pull(1, 2, 3)]
    );
}

#[test]
fn chairs_rotate_so_the_five_seat_deals_next() {
    let c = Chairs::new(&seats(), Seat(2));
    let next = c.next();
    assert_eq!(next, Chairs::new(&seats(), Seat(0)));
    assert_eq!(next.next().next(), c);
    assert_eq!(c.order().map(|s| c.quota(s)), [5, 3, 2]);
}

#[test]
fn options_are_checked() {
    for deals in MATCH_LENGTHS {
        let opts = ThreeTwoFiveOptions {
            deals,
            exchange: Exchange::None,
        };
        assert!(deal(&opts, &seats(), None, None).is_ok());
    }
    let four = ThreeTwoFiveOptions {
        deals: 4,
        ..Default::default()
    };
    assert!(matches!(
        deal(&four, &seats(), None, None),
        Err(RuleError::InvalidOptions(_))
    ));
    assert!(matches!(
        deal(
            &ThreeTwoFiveOptions::default(),
            &SeatSet::first_n(4),
            None,
            None
        ),
        Err(RuleError::InvalidOptions(_))
    ));
}

#[test]
fn the_public_view_has_no_hand() {
    let s = spades_named(None);
    let own: PrivateHand = [(SlotId(0), card("AS"))].into_iter().collect();
    let mut seen = ThreeTwoFive.view(&s, Seat(0), &own);
    assert_eq!(seen.hand.len(), 1);
    seen.hand.clear();
    assert_eq!(Some(seen), ThreeTwoFive.public_view(&s));
}
