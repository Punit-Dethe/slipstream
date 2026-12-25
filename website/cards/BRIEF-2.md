# Second round: the same personality, found at a glance

Read BRIEF.md first for the app facts, taste and drawing limits. Where the two differ, this file wins.

## What the owner said about round one

"This is great... keep the artisticness while still keeping some readability. All cards should be the same size. If I'm scrolling through, how can we make it easy to understand what is what, to quickly get to what I need? Quickly scannable." They dropped a direction with generated artwork for being too much while scrolling. They liked Type, but it was a lot in motion. They want different approaches.

## The rules of this round

1. **Same box.** Every card is exactly 172 x 134 with one corner radius for the whole design. No other outlines, no turned cards, no cards that look smaller than their neighbours.
2. **Kind before words.** You can tell a link from a file from a password while the row is moving, from colour and one big shape. Same kind, same look, always: three links are clearly three links. At most eight looks in total, so they can be learned in a day: text (also list, number, address), code (also command), link, colour, file (its families are variants of one look), audio, secret, image.
3. **Words in one place.** The first line of the content starts at the same x and y on every card, so the eye runs along one line. At most two text sizes for content, 13 px or more, 4.5:1 contrast or better, never over artwork.
4. **Kind and age in one place.** One quiet line, same position on every card.
5. **Art has its own space.** It may be bold, but it stays out of the words and never repeats the information as noise.
6. **Quiet while scrolling.** Nothing moves by itself or while scrolling. On hover at most one small movement.
7. A long row must stay calm: no more than a few strong colours on screen at once in a normal mix of cards.

## How it is built

`website/cards/index.html` shows every design with the same 36 cards (`shared/cards.js`), the same Shelf and a switch. A design is two files: `designs/<key>.js`, which calls `design(key, name, make)`, and `designs/<key>.css`, with every rule scoped under `.d-<key>`. `make(card)` returns the inside of one card. The shell (`shared/shell.*`, not yours to change) gives the box, the blue selection ring, the hover buttons (top right, so nothing vital sits there) and the theme (`html.light`). `.card.starred` is starred: draw the star yourself, bottom right or wherever it is always in the same place. Pictures are at `IMG + card.src`. Fonts already loaded: Hanken, Newsreader, Cascadia, Selawik.

## The test

- Screenshot the row at real size, then the same picture blurred by about 6 px and shrunk to half. Every kind must still be recognisable in the blurred one.
- Cover the kind labels in your mind: is it still obvious?
- Pick a card ("Rental agreement") and time your own eye on the row: it should be found by colour first, then by its first word.
