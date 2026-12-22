# 3-2-5 — rules as implemented

Crate: `crates/games/three-two-five` (`cipher-cards-three-two-five`), game id `three-two-five`. Also written 325, 2-3-5 or 5-3-2, and called Teen Do Paanch (Hindi/Urdu) or Teen Dui Panch (Nepali). It is a trick-taking game for three from India, Pakistan and Nepal: each seat has a quota of tricks (5, 3 and 2, ten in all), and a player who beats their quota gains an advantage over the players who fell short in the next deal.

## Players and cards
- Exactly 3 players, each on their own. No coins.
- A **30-card pack**: A K Q J 10 9 8 of every suit plus the 7♥ and 7♠ (all sources). Cards rank A high down to 8 (and 7) in each suit. Building it needed a new core deck kind, `DeckSpec::Stripped` (house rule 1).
- Play goes round in seat order (the sources' anticlockwise; pagat's clockwise variant is the same game seen from the other side of the table).

## Seats and quotas
- Each deal has a **dealer**. The seat after the dealer must take **5** tricks, names trump and leads the first trick; the next seat must take **3**; the dealer must take **2**.
- The first dealer is the last seat, so the first seat names trump first (house rule 6). After each deal the **5-seat deals next**, so the quotas move one seat: 5 → 2, 3 → 5, 2 → 3.

## The deal and trump
1. Five cards each, starting with the 5-seat, then the 3-seat, then the dealer.
2. The 5-seat looks at its five cards and **names any suit as trump**.
3. Three more cards each, then two each, in the same order, so everyone holds ten. All 30 cards are dealt.

## Play
- The 5-seat leads any card. The others play in seat order.
- **Follow suit** if able; a player without the led suit plays any card. There is no duty to trump or to beat the cards already played.
- The highest trump wins the trick, or, with no trump in it, the highest card of the led suit. The winner leads the next trick.
- All ten tricks are played, even once every quota is settled.

## Scoring and the match
- Each player scores **one point per trick** taken (pagat, chai.games and cardgamescafe). The views also show each player's tricks against their quota (nepali.games scores that difference; house rule 5).
- A **match** is a fixed number of deals, a multiple of three so every player holds each quota equally often: 6 by default (nepali.games and cardgamescafe), or 3 or 9. The highest total wins; a shared top total is a shared win. The match ends the room game (`HandOver { game_over: true }`).

## Pulling cards
A player who took more tricks than their quota **pulls** one card, blind, from the hand of a player who fell short, for every trick over, and gives a card back each time (pagat, chai.games, cardgamescafe).
- After a deal, each trick a player took over their quota is a pull from a player under theirs, one for one. There are none in the first deal, after a deal where everyone made their quota exactly, or after the last deal.
- The pulls are made in the next deal once all ten cards are dealt and trump is named, before the first lead. Who pulls from whom follows the sources' order, using the seats of the next deal: pullers go in the order 5-seat, 3-seat, dealer, and each pulls from the short players dealer first, then the 3-seat, then the 5-seat.
- **A pull:** the puller picks one of the short player's cards face down and it moves to the puller's hand. Only the puller sees it.
- **The card back:** the puller then gives one card of its choice back, face down. It may not be the card just pulled, and it must come from a suit the puller holds at least three of when giving (so it keeps two of that suit; pagat). Every ten-card hand has such a suit. The puller may pull a card it gave back earlier; that only wastes the pull.
- Cards change hands through the dealer's private hand-over (`Effect::Transfer`), so no other seat, and no watcher, learns which card moved (house rule 2).
- Host option `exchange: None` plays with no exchange at all.

## Host options (`ThreeTwoFiveOptions`)
| Option | Default | Choices | Source |
|---|---|---|---|
| `deals` | 6 | 3, 6, 9 | nepali.games ("hands in a match"), chai.games (3 or 6), cardgamescafe (6) |
| `exchange` | `Pull` | `Pull`, `None` | the pull in pagat, chai.games and cardgamescafe; `None` as a plain game |

## House-rule choices and variants
These are choices made by the implementation. Items marked **(approved)** were decided by the user; all ten are.

1. **A stripped deck in core (core change).** **(approved after PR #47)** Core only knew whole 52-card packs. `DeckSpec::Stripped { cards: CardSet }` is a game-neutral deck of any chosen cards of one pack, in canonical card order; a `CardSet` is a 52-bit mask, so it encodes in 8 bytes and cannot hold a card twice. The dealers already work from `DeckSpec::cards()` and `card_count()`, so neither the insecure nor the mental dealer changed. Other stripped-pack games (28, 29, Euchre, Piquet) can reuse it.
2. **The card given back is checked at the end of the deal.** **(approved: the user chose the real pull and end-of-deal checking; its details after PR #49)** Peers cannot see the puller's hand, so "from a suit you hold three of" cannot be checked when the card is given. The rules check in public what they can (it is not the card just pulled, and the puller holds it) and record the puller's hand at the time. Once every card has been played face up the suit counts are known: a puller whose card back came from a suit it held fewer than three of is penalized like a revoke (it scores no tricks for the deal, the other two at least their quota). When a revoke ends the deal early, the cards back are not judged. Each seat's own device offers only legal cards, so only a broken or cheating client can trigger it. Pagat's recorded variants that avoid the hand-over (owing a trick instead of a card) are not offered.
3. **No permanent high sevens.** **(approved after PR #47)** Pagat, nepali.games and chai.games describe a variant where the 7♥ and 7♠ are the top trumps whatever suit is named; pagat, nepali.games' standard table and cardgamescafe play them as low cards, as here. It can be added as an option.
4. **Trump is always named.** **(approved after PR #47)** Nepali.games lets the 5-seat turn the next three cards up instead, and pagat lists choosing by a turned-up card; not offered.
5. **Scoring is one point per trick** **(approved after PR #47)**, as pagat, chai.games and cardgamescafe score it. Nepali.games scores tricks minus quota. Over a match of whole rotations each player holds every quota equally often, so both rank the players the same; the views show both numbers.
6. **The first dealer is the last seat** **(approved after PR #47)** (as in Seep), so the host's seat names trump first. Pagat suggests drawing a 5, a 3 and a 2 from the discarded cards. The deal then always rotates; pagat's "the loser deals" variant is not offered.
7. **No bonus for all ten tricks** **(approved after PR #47)** (pagat's +5 variant).
8. **Following suit is checked when the card is turned face up.** **(approved after PR #47)** Peers cannot see a hand, so a card of another suit is accepted as a claim to have none of the led suit, and each seat's own device offers only legal cards. If a player later plays a suit they claimed to lack, that is a **revoke**: the deal stops at once, the revoker scores no tricks for it, and the other two score at least their quota (what they had won, if more). The sources name no penalty; this one only a broken or cheating client can trigger.
9. **An aborted deal is replayed** **(approved after PR #47)**: when a player leaves mid-deal and the room deals again, the new deal starts from the match as it stood before the aborted one (same dealer, same pulls due). With exactly three players a removal ends the room game anyway.
10. **Shuffle rounds: 40, the floor** **(approved after PR #47)** (`ShuffleRounds::MIN`), as for the other coin-less games: no coins ride on hidden cards, and a match shuffles six times.

## UI notes
- **The table:** the three seats round the table with each one's quota, tricks taken, and the pulls due from them ("loses 1 to you"); the trump suit; the trick in play order with the led suit and who is winning it; the last trick.
- **Pulling:** the puller's hand area shows the backs of the short player's hand to pick one (a card it gave back there earlier is dimmed); then its own hand, with only the cards it may give back lit. The others see who is pulling from whom.
- **Naming trump:** the 5-seat sees its five cards and picks a suit; the others see "X is naming trump".
- **A turn:** offer only legal cards: the led suit when the player holds it, otherwise any card.
- **The hand:** grouped by suit (♠ ♥ ♣ ♦, so colours alternate), low to high in each suit (the registry's `HandOrder::Suit`).
- **After a deal:** each player's tricks against quota, the points, the running totals, the pulls the next deal starts with, a penalized card back, and at the end the match winner(s).
- Spectators see the same table with no hand.
- **Sounds:** the deal, each card, your turn; winning (or sharing) the match plays the win cue and losing it the lose cue (none for watchers).

## Sources
These are the sources consulted for this implementation, and the same list is in `GameMeta::sources()` for UIs. A Wikipedia article on the game was looked for but not found, so it is not cited.
- [pagat.com: 3-2-5](https://www.pagat.com/quotawhist/3-2-5.html) gives the base rules:
  - the 30-card pack with the 7♥ and 7♠, the quotas (dealer 2, the 5-seat names trump and leads, the third seat 3) and the deal of 5, trump, then 3 and 2;
  - following suit with no duty to trump or beat, the highest trump or highest card of the led suit winning, the winner leading;
  - one point per trick, the deal passing so the 5-seat deals next;
  - pulling cards (blind pull, a different card back, two of its suit kept), its order, and none in the first deal or after everyone makes quota;
  - the variants: clockwise play, trump from a turned-up card, keeping one card of the suit, permanent high sevens, +5 for all ten tricks, transferring a trick instead of having a card stolen, the loser dealing.
- [Nepali Games: How to play 3-2-5](https://nepali.games/325/how-to-play) confirms the pack, seats, deal and play; it scores tricks minus quota, plays six deals as standard (three or nine as settings) and explains why a match is a multiple of three. It lists high sevens, keeping one of the suit, the loser dealing and "owing a trick instead of a card: the first trick they win next hand goes to the player they owe".
- [chai.games Khel Kitab: Teen Do Paanch](https://chai.games/khel-kitab/teen-do-paanch) confirms the pack, quotas, deal, play, one point per trick over three or six deals, the pulls and their order, and lists high sevens, clockwise play, looser returns and quota scoring as house rules.
- [Card Games Cafe: 3-2-5](https://cardgamescafe.com/rules/3-2-5-card-game) confirms the deal, play, one point per trick and the pull order by the new deal's seats, over a six-deal match.
