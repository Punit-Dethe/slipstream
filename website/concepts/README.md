# Slipstream website concept

One concept, `1-first-light`. Open `1-first-light/index.html` in a browser; there is no build step and nothing is loaded from the network.

## The idea

One screen, one day, one colour. The display in the hero grows until its edge is the edge of the browser window. From then on the window behaves like the desktop: a colour is copied out of the sunrise, it goes up to the edge, and the Shelf comes out with it.

Visitors can pick that colour themselves. The same card then turns up in every part of the page: large among the cards, dragged onto Quick Send and onto the phone, loose in an almost empty section, and still first on the Shelf at dusk, next to the download button.

The Shelf is live from the end of the hero down. Rest the cursor on the chosen edge of the window or press Ctrl+Shift+V. The edge, docked or floating, and dark or light are the visitor's choice and stay for the rest of the page. Copying text on the page (Ctrl+C) puts it on the Shelf too.

## Files

| File | What it is |
| --- | --- |
| `index.html`, `style.css`, `script.js` | The page. Without JavaScript, or with reduced motion on, it is a shorter page with the same content. |
| `shelf.css` | The Shelf, cards, Quick Send, preview and notice, with values from `crates/cloudwind-shelf-ui/ui/*.slint`. `--u` is one logical pixel of the app at its default size. |
| `fonts/` | Hanken Grotesk, Selawik and Cascadia Mono, all under the SIL Open Font License; the licences are in the folder. The Shelf uses Segoe UI and Consolas, like the app, wherever they are installed. |
| `img/` | The mountains and the still lifes were rendered for this page. `carina.webp` is NASA's public domain image of the Carina Nebula. |

The logo and icon paths come from `assets/brand/` and `icons.slint`. The memory figures in the footer are the ones in the main `README.md`.

Privacy and Terms are placeholder links.
