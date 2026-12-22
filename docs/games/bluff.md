# Bluff — rules as implemented

Crate: `crates/games/bluff` (`cipher-cards-bluff`), game id `bluff`. Also known as Cheat, I Doubt It or Bullshit; this is the Indian "Bluff" form, in which a whole round claims one rank.

## Players and cards
- 2–10 players. No coins.
- One 52-card pack, or two packs (104 cards) as a host option (`BluffOptions { decks: 1 | 2 }`). In a two-pack game the two copies of a card are equal.
- The whole deck is shuffled and dealt face down, one card at a time in seat order starting with the first seat, so hands differ by at most one card.

## Play
- The first seat leads the first round.
- **Lead:** the leading player names any rank and plays 1 or more cards face down, claiming they are all of that rank. The cards need not match the claim.
- **Turn:** play goes around the table in seat order. On your turn you may:
  - **Play** 1 or more cards face down, claiming the round's rank;
  - **Pass** — you may not play again this round (you are skipped until the round ends);
  - **Challenge** the previous play (see below).
- A play holds at most as many cards as the deck has of each rank: 4 with one pack, 8 with two.
- **Round passed out:** when the turn would come back to the player of the last play because everyone else has passed, the pile is removed from play without being revealed, and that player leads a new round with any rank.

## Challenge
- Only the player whose turn it is may challenge, and only the play right before it.
- Only the **challenged play** is turned face up for everyone (pagat). It was **truthful** only if every one of its cards is of the claimed rank.
  - Truthful: the challenger picks up the whole pile and the challenged player leads the next round.
  - Not truthful: the challenged player picks up the whole pile and the challenger leads the next round.
- The rest of the pile goes to the loser **face down**: the dealer hands each card over privately from the player who played it (`Effect::Transfer`), so only the loser learns them. The challenged play's cards were seen by everyone, so they stay known in the loser's hand (`known_held`).

## Winning
- A player who plays their last card(s) has gone out, but wins only if that play stands. The next player may then only **challenge** or **pass** (playing is not offered):
  - pass: the play is accepted and the player wins;
  - challenge, play truthful: the player wins;
  - challenge, play not truthful: the player picks up the pile and play continues.
- If nobody is left to answer (everyone else has passed), the player wins at once.
- The game is one hand; it ends as soon as someone wins (`HandOver { game_over: true }`).

## House-rule choices and variants
These choices are made by the implementation, not the host (only the deck count is a host option):
1. **Same rank for the whole round** (the pagat "Bluff" variant), not the rising-rank sequence of Cheat.
2. **Only the next player may challenge**, as part of their turn (requirements §4: "the next player may challenge"). In the sources any player may call, and the first caller wins the race. With signed, sequenced actions, a turn-based challenge avoids races between peers.
3. **At most "cards per rank" per play** (4 or 8). The sources set no maximum.
4. **First seat leads**, instead of a random player or the player to the dealer's left.
5. **Passing on a player's going-out play accepts it** (they win at once). Otherwise the pass rule is as in the source: a seat that passed is skipped for the rest of the round.
6. **The game ends with the first winner.** The variant in which play continues to rank all players is not implemented.
7. No jokers.

## UI notes
- **At a challenge** the claimed cards (the challenged play, `last_challenge.shown`) are shown face up to all players for a moment.
- **After the pickup** the UI no longer displays them. Picked-up cards are drawn like any other card: face up in the owner's own hand, as backs in other hands. The engine still keeps the challenged cards public (`known_held`), since everyone saw them; the UI simply does not draw them as known. The rest of the pile is never shown to anyone but the loser.

## Sources
Consulted for this implementation. The same list is in `GameMeta::sources()` for UIs.
- [pagat.com: I Doubt It (variant "Bluff")](https://www.pagat.com/beating/doubt.html) is the base rules, from the West Bengal "Bluff" variant:
  - the lead names any rank and plays one or more cards;
  - the others claim the same rank or pass, and a seat that passed may not play again that round;
  - if everyone passes, the pile is discarded unseen and the last player leads;
  - after a challenge, the winner of the challenge leads.
- [pagat.com: Cheat / I Doubt It](https://www.pagat.com/beating/cheat.html) gives the challenge outcome (any card not of the called rank makes the play a lie) and the rule that a player wins only once their last play survives a challenge.
- [Wikipedia: Cheat (game)](https://en.wikipedia.org/wiki/Cheat_(game)) gives two packs (104 cards) as a host option.
