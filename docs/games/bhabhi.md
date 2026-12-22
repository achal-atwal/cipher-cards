# Bhabhi — rules as implemented

Crate: `crates/games/bhabhi` (`cipher-cards-bhabhi`), game id `bhabhi`. Also called Getaway (pagat's name), Thulla, Bhabhi Thulla, Laad, Kazhutha or Donkey. It is a shedding game from the Punjab: follow suit, and a player who cannot follow plays a **thulla** that stops the trick and makes the trick's leader pick it up. Players who empty their hands get away; the last player holding cards loses.

Pagat notes that the name "Bhabhi" ("brother's wife", applied to the loser) is offensive in Punjabi culture. The game keeps the name the requirements use (approved), but the interface calls the last player "the loser", never "the Bhabhi" (house rule 1).

## Players and cards
- 3–10 players, each on their own. No coins.
- One 52-card pack, as the requirements say (pagat's two-pack variant for big tables is not offered; approved). Cards rank A K Q J 10 9 8 7 6 5 4 3 2 in each suit; suits have no order and there are no trumps.
- **Deal:** the whole deck is dealt face down, one card at a time in seat order from the first seat, so hands differ by at most one card.
- Play goes round in seat order (pagat's clockwise).

## The first trick
- The player holding the A♠ **opens** by playing it face up.
- Every other player then plays one card, in seat order from the opener. A player holding a spade must play a spade; one without may play any card, and in this trick such a card does **not** stop the trick.
- The whole first trick goes face down to the **waste pile**, out of play, and the opener leads the second trick.

## Later tricks
- The **leader** plays any card face up; its suit is the led suit.
- The other players still in the game play in seat order. Each must play a card of the led suit if they hold one (any of them).
- **Thulla:** a player with no card of the led suit plays any card. The trick stops at once (later players do not play), and the player of the highest card of the led suit **picks up** every card of the trick into their hand and leads the next trick. Picked-up cards are known to everyone.
- **Clean trick:** if everyone still in the game follows suit, the trick goes to the waste pile and the player of the highest card of the led suit leads the next trick.

## Getting away
- After each trick, a player with no cards who does not have to lead has **got away**: they are out of the game and safe.
- **The last card wins a clean trick** (the "power" with an empty hand): the host option `last_card` decides.
  - `Waste` (default, pagat's main rule): the player draws one card **at random from the waste pile** and must lead it. The candidates are the waste pile as it was before the trick just won was thrown on it (house rule 2). The dealers pick the card (see "The random draw" below); it is already face up, so everyone sees it as the lead. If the pile has no candidate (only when the opening trick is the whole pile), the player draws from the next player as under `DrawNext`.
  - `DrawNext` (pagat's variant 2): the player draws one face-down card, blind, from the hand of the next player in seat order who still has cards, and must lead it. The drawn card is turned face up as the lead. If that empties the other player's hand, the other player has got away.
  - `GetAway`: with at least two other players still in, the player gets away anyway and the next player in seat order who still has cards leads. With only one other player left, the player draws from the waste pile as under `Waste`.
- **Two players left, a drawn lead and a thulla:** if the player who drew (from the waste pile or the other hand) leads the drawn card and the only other player cannot follow, the player who drew loses at once (pagat's two-player rule: the other player could otherwise always avoid the lead).
- **Taking the next hand** (host option `take_hand`, off by default): a player with the lead of a later trick may, before leading, take every card of the next player still in, who has then got away. The taker then leads as usual. Cards nobody has seen are handed over face down, so only the taker learns them; picked-up cards are public and just change hands. See house rule 5 for the limits.
- **End:** when only one player is still in, that player loses and the room game ends (`HandOver { game_over: true }`). If all remaining players play their last cards to one clean trick, the winner of that trick has the power with nobody to draw from, and loses (pagat's two-player ruling). When the game ends early (the two-player thulla on a drawn lead), the other player counts as got away even with cards left.

## The random draw from the waste pile
Every card in the waste pile was played face up, so nothing has to be hidden or reshuffled: the draw needs only a random choice among public cards that no player can predict or steer. The rules ask for it with `Effect::Pick(candidates)` and get the one picked card back through `on_reveal`.
- **Mental dealing:** each seat publishes one pick share, derived from the secret key it committed to at the start of the hand and bound to the room, hand, pick number and candidates, with a proof that it used that key. The pick is a hash of all the shares together, so it is uniform as long as one seat is honest. A seat can only withhold its share, which stalls the game until it is timed out, the same as withholding a card share.
- **Cost:** one small message per seat (about 140 bytes) and well under a millisecond of work per peer, even at 10 seats. A reshuffle of the waste pile with a shuffle proof would cost hundreds of times more and take a turn from every seat in sequence.
- Details: `docs/architecture.md` ("Random picks") and `crates/dealer-mental/CONTEXT.md`.

## Host options (`BhabhiOptions`)
| Option | Default | Choices | Source |
|---|---|---|---|
| `last_card` | `Waste` | `Waste`, `DrawNext`, `GetAway` | pagat's main rule and variants 2 and 3, Thulaa and Khel Kitab "House rules" |
| `take_hand` | `false` | `false`, `true` | pagat's "taking cards" variant, Khel Kitab "House rules" |

## House-rule choices and variants
These are choices made by the implementation. Items marked **(approved)** were decided by the user.

1. **(approved) The name.** The game id and the name shown are "Bhabhi", as in the requirements. Pagat files the game as Getaway because "Bhabhi" is an insult to women in Punjabi culture, and Thulaa and Khel Kitab advise neutral words for the loser. The views and the interface say "loser".
2. **(approved) The random draw from the waste pile is the default.** It needed a new dealer service (random picks among public cards, an approved core and dealer change); the blind draw from the next player stays as the `DrawNext` option. The candidates leave out the trick just won: pagat's player draws "before the cards from the trick just played are thrown onto the pile", so a player cannot draw back the card that just won.
3. **(approved) A blind draw takes only unknown cards.** Picked-up cards are public, so if the drawer could take one it would not be blind. The draw is from the other player's cards nobody else has seen; only if all of them are known may any be taken.
4. **(approved) Room game = one deal.** Pagat: "there is no formal scoring system, but … players may like to keep track of how often each player has lost". A deal ends the room game. A series with a loss count (through `GameRules::next_hand`, like Seep's matches) can be added as a host option later.
5. **(approved after PR #51) Taking the next hand is a host option, off by default.** Pagat and Khel Kitab describe an optional move: before any trick a player may take the whole hand of the next player, who then gets away. The taken cards stay face down: the rules ask for the dealers' hand-over (`Effect::Transfer`), so only the taker can read them (re-encrypted to the taker under mental dealing). The limits are choices of this implementation:
   - Only the player with the lead may take, before leading. Pagat allows any player before any trick; with signed, sequenced actions the turn avoids races (as in house rule 6).
   - Not at the opening: the first trick is the A♠ and always goes to the waste pile.
   - At least three players must be in. With two, taking would leave the taker alone holding cards, so it would lose at once.
   - At most once per trick for each player; the taker then leads.
   - The taker no longer counts as void in any suit (the taken cards may hold it), so a later card of such a suit is not a revoke (house rule 8).
6. **(approved at the M5 close-out) The first trick goes in seat order** from the opener. Pagat allows the other players to play in any order in that trick; with signed, sequenced actions seat order avoids races.
7. **(approved at the M5 close-out) The deal** starts at the first seat with no dealer rotation (one deal per room game, house rule 4). Pagat recommends taking turns to deal so the extra cards move around.
8. **(approved at the M5 close-out) Following suit is checked when the card is turned face up.** Peers cannot see a hand, so a thulla is accepted as a claim to have no card of the led suit, and each seat's own device offers only legal cards. If a player later plays a suit they claimed to lack (and have not picked up since), that is a **revoke**. Following pagat's penalty for mistakes, the revoking player picks up the trick and leads the next one.
9. **(approved at the M5 close-out) A false opening** (a card other than the A♠ played to open; only a broken or cheating client can do it) is shown to everyone and stays in that player's hand, and the game waits for the A♠.
10. **(approved at the M5 close-out) With no waste card to draw** (the last card won the opening trick, which is the whole pile), the player draws from the next player instead; `GetAway` with one other player left draws from the waste pile.
11. **(approved at the M5 close-out) No penalties for playing out of turn or after a thulla**: the rules accept only legal moves, so those mistakes cannot happen.
12. **(approved at the M5 close-out) Shuffle rounds: 40, the floor** (`ShuffleRounds::MIN`), not the default 80, as for Bluff and Seep.
    - No coins ride on hidden cards, so a cheating chance of `2^-40` per shuffle is enough for a social game.
    - The whole deck is dealt at once to up to 10 players, which is the slowest shuffle and deal the app does. The lobby's estimate is about 1.1 s for 10 seats and 52 cards at 40 rounds, against 2.2 s at 80.
    - The host can still raise the rounds per room.

## UI notes
- **The table:** each player's card count and whether they have got away; the current trick in play order with the led suit, the leader and the highest card so far; the size of the waste pile.
- **The opening:** before the A♠ is played, say who must open only to that player ("You hold the A♠: open with it"); others see "waiting for the A♠".
- **A turn:** offer only legal cards: the led suit when the player holds it, otherwise any card (mark it as a thulla).
- **A thulla:** show the stopped trick with who picks it up, then the picked-up cards in that player's hand as known cards (everyone may see them). As built, the trick's cards and the pickup stay on the table as the "last trick" line until the next trick ends, with a sound of their own.
- **The hand:** grouped by suit (♠ ♥ ♣ ♦, so colours alternate), low to high in each suit, so the cards that may follow stand together (the registry's `HandOrder::Suit`).
- **A draw from the waste pile:** say who is drawing while the dealers pick (`Step::Dealing`), then show the drawn card as the lead.
- **A draw from the next player** (`DrawNext`): when the seat to act must draw, show the next player's face-down cards to pick from (the known ones greyed out if unknown ones remain), then the drawn card as the lead.
- **Taking the next hand** (`take_hand`): with the lead, the player may take instead of picking a card (`t` in the terminal app); the table then says who took whose cards and how many, and that the other player got away, until that trick ends. The taken cards join the taker's hand as unknown cards for everyone else.
- **Getting away:** mark each player who has got away, in order, and at the end name the loser neutrally ("X lost").
- Spectators see the same table with no hand.
- **Sounds:** the deal, each card, your turn, a thulla's pickup; getting away plays the win cue and losing the lose cue (none for watchers).

## Sources
These are the sources consulted for this implementation, and the same list is in `GameMeta::sources()` for UIs. A Wikipedia article on the game was looked for but not found, so it is not cited.
- [pagat.com: Getaway](https://www.pagat.com/inflation/getaway.html) gives the base rules:
  - the deal, the A♠ opening, the first trick always going to the waste pile;
  - following suit, the thulla ("tochoo") stopping the trick and the highest card of the led suit picking up, clean tricks to the waste pile;
  - getting away, the last card that wins a clean trick, and the two-player rules;
  - the random draw from the waste pile, before the trick just won is added;
  - the variants: two packs for more than eight players (not offered), the draw from the next player's hand, getting away with the power, and taking the next player's cards (the `take_hand` option);
  - the note on the offensive name.
- [Thulaa: How to play Bhabhi](https://thulaa.com/how-to-play) confirms the main rules (the A♠ opens, follow suit, thulla stops the trick and the highest of the led suit picks up, clean tricks discarded, the last player holding cards loses). It lists the last-card variants (get away anyway, draw from the waste pile, or draw from the next player) and two decks for seven or more players, and prefers a neutral name for the loser.
- [chai.games Khel Kitab: Bhabhi / Get Away](https://chai.games/khel-kitab/bhabhi) confirms the opening trick (everyone plays, it is always discarded), the stopping thulla and the last-card draw from the waste pile. Its house rules list drawing from another player's hand instead, getting away while three or more players remain, and taking the next player's hand, and it advises neutral labels for the loser.
