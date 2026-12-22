# Seep — rules as implemented

Crate: `crates/games/seep` (`cipher-cards-seep`), game id `seep`. Also called Sweep, Sip, Siv or Shiv. This is the 100-point game of northern India described by pagat, a fishing game related to Casino.

## Players and cards
- 4 players in two fixed partnerships, partners opposite each other; or 2 players, each on their own. 3 players are refused. No coins.
- One 52-card pack, no jokers.
- **Capture values:** ace 1, 2–10 face value, jack 11, queen 12, king 13.
- **Seating:** seat order is the order of play. Pagat plays counter-clockwise, so "the player to the right" is the next seat in seat order.
- **Sides:** seats in even positions of the seat order (first, third) are side A and the others are side B.

## The deal and the bid
- **Dealer and bidder:** the last seat deals the match's first deal; later dealers follow the rotation under "Scoring". The bidder is always the seat after the dealer in play order.
- **The bidder's cards:** the dealer deals the bidder 4 cards face down. The bidder must **bid** a value from 9 to 13 that it holds (for example 9, 10, 9 and 4 can bid 9 or 10).
- **No bid possible:** a bidder holding no card above 8 **throws in**. The four cards are shown, and the deal is void and re-shuffled. That redeal is a new room hand with a fresh shuffle, and the same seat deals and bids again.
- **The floor:** after the bid, 4 cards are dealt face up to the floor as loose cards.
- **The bidder's first play** must use the bid value in one of three ways:
  - build a house of the bid value;
  - capture with a card of the bid value;
  - throw a card of the bid value, if it captures nothing.
- **The rest of the deal:** after that play the dealer deals everything else in packets of 4, in play order from the bidder. The bidder then holds 11 cards and everyone else 12.
- **Two players:** the bidder gets 8 more cards and the dealer 12. After both have played 12 cards (24 plays), each gets a second hand of 12. Loose cards stay on the floor across that point.

## Play
Play goes round in seat order from the bidder. A deal has 48 plays.

A turn is two actions:
1. **Play** a card face up.
2. Say what the card does: **capture**, **build** or **throw**.

### Capturing
- The played card takes every loose card of its value, every set of loose cards adding up to its value, and the house of its value if there is one.
- **Captures are compulsory and maximal.** If the card is not used in a house and can take anything, it must take as many disjoint sets as fit.
- **Choosing between sets:** when sets overlap, the player picks one maximal choice. For example, with 2, 3, 5, 6 loose a jack takes 2+3+6 or 5+6.
- **Houses are never part of a set:** a queen cannot take a 9-house plus a loose 3.
- Captured cards go face down to the side's pile. The seat becomes "last to capture".

### Throwing
- A card that captures nothing (and is not built into a house) stays on the floor as a loose card.
- A card that can capture may not be thrown.

### Houses (ghar)
A house is a pile of 2 or more cards worth 9 to 13 that only a card of exactly that value can capture, and only as a whole. There is at most one house of each value.

- **Owners and the keep-a-card rule:** every house has at least one owner, who must keep a card of its value in hand until the house is captured or broken. You may only make a house of a value you hold yourself, even if your partner is known to hold it.
- **Building an ordinary house:** add a card from hand to loose cards so they total 9–13, for example 6+5 or 6+2+3 for a jack-house. The seat becomes the owner.
- **Cemented houses (pukka):** a house that holds its value more than once can be added to but never broken. A house is cemented by:
  - adding a card equal to its value;
  - adding a card that, with loose cards, makes its value (a 3 on a loose 7 for a 10-house);
  - breaking another ordinary house into it (a 3 on a 9-house joins a queen-house).
- **Loose cards joining houses:**
  - When a house of a new value is made, every loose card of that value and every loose set adding up to it joins automatically, which cements the house. For example, 5+4+3 with a loose queen makes a cemented queen-house.
  - When cementing or adding to an existing house, extra loose sets are optional, but a loose card of exactly the house value must join (a house and a loose card of the same value never sit side by side).
  - Holding two 9s with a 9 loose, you may play one 9 onto it for a cemented 9-house.
- **Ownership when adding:**
  - Adding to your own or your partner's house leaves its owners unchanged. You may add to your partner's house without holding the value yourself.
  - Adding to an opponent's house makes you a second owner, so you must also keep the value.
- **Breaking:** add a card from hand to someone else's ordinary house (your partner's or an opponent's), raising it to a higher value that you hold. The house becomes yours.
  - You may not break your own house or a cemented one.
  - A loose card cannot be used to break a house.
  - If the new value equals loose cards or sets, they join and cement it (an ace on a 9-house with a loose 6 and 4).
- **Limited houses:** under this host option, at most two houses may be on the floor.

### Sweeps (seep)
- A capture that leaves the floor empty is a **sweep**.
- It scores 50 points.
- A sweep on the deal's first play (the bid card) scores 25.
- A sweep on the deal's last play scores nothing.

### End of the deal
- After 48 plays, loose cards left on the floor go to the side that captured last.
- Every house has been captured by then, because owners must keep a card of its value until the end.

## Scoring
- **Card points**, 100 per deal:
  - every spade scores its capture value (A♠ 1 … K♠ 13);
  - the other three aces score 1 each;
  - the 10♦ scores 6.
- **Side scores:** each side's score is its card points plus its sweep bonuses.
- **Minimum points:** a side scoring under 9 points in a deal loses a **baazi** (game) at once, whatever the running score was.
- **Running lead:** otherwise the difference is added to a running lead. A side reaching a lead of 100 (the target) wins a baazi, and the lead resets to zero.
- **Next dealer:**
  - The dealer deals again while their side is behind or level; once their side leads, the deal passes to the next seat.
  - After a baazi the deal goes to the partner of whoever would have dealt, counting the baazi winner as the leading side. This matches pagat's three worked examples, which are unit tests.
- **Per-deal result:** the deal's result (`DealResult`) has the piles, card and sweep points, totals, the match after the deal, any baazi it decided and the next dealer. The match rules are in `SeepMatch`.
- **The match across deals:** each deal is one room hand, and the match carries from deal to deal (the core passes a game its previous hand's state, `GameRules::next_hand`).
  - The next deal starts from the last result: its lead, baazis and dealer. The sides stay fixed by seat; the dealer and bidder rotate.
  - A throw-in redeal, or a deal aborted because a player was removed, starts again from where that deal started, with the same dealer.
  - If the seats change between deals (a player removed and another joined), a new match starts, since the sides are no longer the same.
  - **End of the game:** the room game ends with the deal that gives a side its `baazis`-th baazi (host option, default 1).

## Host options (`SeepOptions`)
| Option | Default | Choices | Source |
|---|---|---|---|
| `target_lead` | 100 | 1–1000 | pagat (100); requirements §4 "target score" |
| `minimum_points` | on | on/off | pagat (on) |
| `scoring` | `Standard` | `Standard`, `CardMajority` | pagat main rules / pagat "Scoring variation" |
| `limited_houses` | off | on/off | pagat "Limited houses" |
| `baazis` | 1 | 1–20 | house rule 1: baazis a side must win to end the room game |

`CardMajority` (Karan Juneja's version, as reported by pagat) changes two things:
- 10♦ scores 2, and the side with more than 26 cards scores 4, so the total is still 100;
- a first-play sweep scores the full 50.

## House-rule choices and variants
These are choices made by the implementation. Items marked **(approved)** were decided by the user after PR #29.

1. **(approved) A room game is a match of deals.** The core's game-neutral `GameRules::next_hand` hands each later deal the previous deal's state, and Seep carries the match in it (see "The match across deals").
   - The room game ends when a side has won `baazis` baazis (default 1, so a room game is one baazi, the "game target"). This option is a house rule: pagat describes play continuing baazi after baazi without a fixed end.
   - Scoring through coins was rejected: requirements §4 says Seep has no coins, coins cannot go negative, and coins cannot carry the dealer rotation.
2. **(approved) The bid is always on.** Requirements §4 lists "bidding" as a host setting, but none of the sources read describes Seep without the bid, so there is no option to turn it off.
3. **First dealer** is the last seat, so the first seat bids. In the sources the first dealer is chosen at random, and the rules have no randomness.
4. **The floor is dealt face up after the bid.** In the sources it is dealt face down and turned up after the bid. The cards are the same deck slots either way.
5. **Two-step turn.** Play the card face up, then say what it does. Every move is then checked against public cards by every peer.
6. **Keep-a-card rule on the owner's device.**
   - Peers cannot see a hand, so the shared rules cannot check that an owner (or a new house's builder, or the bidder) holds the value. The seat's own device enforces it: only moves that keep the rule are offered.
   - A modified client that breaks it is caught at the end of the deal, because its house is still on the floor. That house's cards go to the side that owned none of it, or score for nobody if both sides own it, and the value is listed in `forfeited_houses`. The sources do not cover cheating.
7. **A false throw-in** (throwing in while holding a card above 8) is caught when the cards are shown. The cards stay face up and the bidder must bid one of the shown values. This stops a player buying a redeal of a hand they dislike.
8. **A first play that cannot use the bid** (only a cheating or broken client could play such a card) can only be thrown.
9. **Automatic joining when a house is made:** if several maximal choices of loose sets exist, the player picks one. Pagat says the loose cards join "automatically" without saying which partition.
10. **(approved) Minimum 9 counts sweeps.** Pagat counts the "scores" (points for cards plus sweeps), so a side with 0 card points and a sweep is safe. Seep Station counts card points only.
11. **Loose cards left when nobody captured during the deal** score for no one (`unclaimed`). The sources assume someone captured.
12. **Two players:**
    - The bid, dealer rotation and sweep values are as in the four-player game.
    - The second hands are dealt privately when needed, instead of being dealt at the start and set aside face down. The cards are the same deck slots.
    - A sweep on the last play before the second hands scores 50; only the deal's very last play scores nothing.
    - After a baazi the deal goes to the "partner" of whoever would have dealt, which with two players is that same player.
    - Pagat calls the two-player game "a slightly modified form" and gives no further detail.
13. **`CardMajority` ties:** with 26 cards each, nobody gets the 4.
14. **Not implemented:**
    - the 30-point Punjabi game (different card values, sweep scores and target);
    - breaking a house with a loose card while cementing it (a variant mentioned in pagat's discussion);
15. **Changed seats:** if a late joiner or a removal leaves three seats, the next hand cannot start and the game ends (`HandStartFailed`). If the seats change but two or four remain, a new match starts.
16. **Shuffle rounds: 40, the floor** (`ShuffleRounds::MIN`), not the default 80.
    - No coins ride on hidden cards, so a cheating chance of `2^-40` per shuffle is enough for a social game, as for Bluff.
    - Seep also reshuffles more often than other games: a bidder's four cards hold nothing above 8 in about 13% of deals (C(32,4)/C(52,4)), and each such redeal is a full new shuffle.
    - Halving the shuffle time matters more here. The host can still raise the rounds per room.

## UI notes
- **The bid:** before the floor appears, only the bidder has cards (4). Show "bid 9–13" with the values it holds, or "throw in" when it has none above 8. After a throw-in, show the shown cards and a "redeal" notice (`Step::Redeal`).
- **The floor:**
  - Show loose cards and houses.
  - For each house show its value, whether it is cemented (pukka), its owners and its cards (players may look through a house).
  - Show the bid until the first play.
- **A turn:** the engine takes "play card" then "what it does". A UI may let the player pick the card and the move together and send both actions. After the first action the card is face up for everyone (`Step::Resolve`).
  - Offer only `legal_actions`.
  - For a capture, highlight the cards it takes.
  - For a build, show the resulting house value.
- **Captured piles** are face down. Players may look at the latest capture until the next player has played (`last_move.captured`); after that show only the count per side (`captured`).
- **Sweeps:**
  - Mark each sweep, for example with the sweeping card face up across the side's pile as in real play.
  - Show the bonus (`sweeps`, `last_move.sweep`).
  - Warn when a play would leave the floor sweepable, if the UI offers hints.
- **The match:** show the running lead and baazis won (`score`) throughout the deal.
- **End of the deal:** the room starts the next deal at once, so show the score of the deal just finished from the new deal's `last_deal` (the final deal's from `result`): both sides' card points, sweep points and totals, any baazi (including an instant one for scoring under 9), the lead after it and the next dealer. Keep it up until the players dismiss it or the bid is made.

The terminal app's Seep table (M4 step 3, `apps/tui/src/table/seep.rs`) follows these notes, with the two-step turn (the card, then its move from the legal list). It gives no sweepable-floor hints.

## Sources
These are the sources consulted for this implementation, and the same list is in `GameMeta::sources()` for UIs. A Wikipedia article on the card game was looked for but not found (the "Seep" article is about water seeps), so it is not cited.
- [pagat.com: Seep](https://www.pagat.com/fishing/seep.html) gives the base rules, the 100-point northern Indian game:
  - four players in fixed partnerships;
  - the bid of 9 to 13 from the first four cards, with a redeal when no card is above 8;
  - building, breaking and cementing houses, and their owners;
  - compulsory captures of every matching set;
  - sweeps: 50, 25 on the first play, 0 on the last;
  - card points (spades, aces, 10♦: 100), the 9-point minimum, the 100-point baazi and dealer rotation, with worked examples;
  - variants: the two-player game, limited houses, and the scoring variation (10♦ worth 2, plus 4 for the card majority).
- [Seep Station: Seep card game rules](https://seepstation.com/rules) confirms the 100-point rules (it says it follows pagat). It says:
  - captures are compulsory and maximal;
  - the 9-point minimum counts card points only;
  - in the two-player game each player has two hands of twelve, with the floor carried across.
- [GameRules.com: Seep](https://gamerules.com/rules/seep-card-game/) restates the same deal, bid, houses, sweep values, scoring and 9-point minimum.
