# Slipstream website designs

Open an `index.html` in a browser. There is no build step and nothing is loaded from the network.

| Folder | What it is |
| --- | --- |
| `1-first-light/` | The photo page. One desktop, from sunrise to dusk, in one camera move. |
| `4-clips/` | The artistic page. Loose clips find their place on the Shelf, then in collections, then on every device. |
| `2-gather/` | The first try at the artistic page, kept for reference. `4-clips` replaces it. |
| `shared/` | The Shelf, cards, phone and fonts used by the artistic pages. |
| `tools/` | Screenshots of a page at a given scroll position (`shoot.mjs`) and contact sheets (`sheet.mjs`). |

## 1-first-light

The display in the hero grows until its edge is the edge of the browser window. From then on the window behaves like the desktop: a colour is copied out of the sunrise, goes up to the edge, and the Shelf comes out with it. Visitors can pick that colour themselves, and the same card turns up in every part of the page.

After the hero, things fill the whole window one at a time (a link, a note, a photo, the colour) and each folds up into the Shelf as its newest card. A second idea for this part, a wall of cards and a search that narrows it down to one picture (first a type, then a word, then type, date and word on top of each other, as the app's own search does), sits behind the small 1 / 2 switch; the switch and the idea that loses go once one is chosen.

On wide screens nothing is cut between sections. The window steps back and turns out to be the Windows monitor among five devices, the camera walks up to that monitor and the phone, the monitor becomes a laptop with a feather coming down behind it, and the laptop's screen grows into the last section. Each section waits, already in place, behind the one before it. `port` and `hold` in `script.js` keep a window-sized layer inside a smaller frame.

The Shelf is live from the end of the hero down. Rest the cursor on the chosen edge of the window or press Ctrl+Shift+V. Copying text on the page puts it on the Shelf too.

Without JavaScript, or with reduced motion on, both pages are shorter and show the same content. The devices in the sync part are drawn to scale: a 27-inch monitor, 14-inch laptops and phones, with the Shelf as large on them as it is in the app.

## The app on the pages

`shelf.css` holds the Shelf, cards, Quick Send and the notice, with values from `crates/cloudwind-shelf-ui/ui/*.slint`. `--u` is one logical pixel of the app at its default size. The logo and icon paths come from `assets/brand/` and `icons.slint`.

## Fonts and pictures

The fonts are under the SIL Open Font License; the licences are in the `fonts/` folders. The mountains and still lifes were rendered for these pages. The Carina Nebula and the Moon are NASA pictures in the public domain, and the prints and the feather are public domain or CC0. Each page lists its own pictures at the bottom.

## Privacy and terms

`1-first-light/privacy/` and `1-first-light/terms/` hold the same text as the pages on the `gh-pages` branch, plus a short summary and a part about the website itself. Keep both in step when data handling changes.
