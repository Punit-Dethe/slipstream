# Card designs for the Slipstream Shelf

Slipstream is a clipboard app. What you copy becomes a small card on the Shelf, a dark panel that slides out of the edge of the screen. Pictures and videos already look like what they are. Everything else (text, links, colours, files, code, passwords) is a grey card with an icon. Those need personality: a card you recognise at a glance and enjoy looking at.

These are HTML designs only. Nothing in the app changes.

## What the owner asked for

This is a redesign of the cards in the real application, not a website section. In the owner's words: today they are "very bland", made that way for usability and accessibility; "if you were to go in a completely different direction, maybe add some artistic touch", "some different style design". So take a clear artistic position that somebody could name after one look. A tidier version of the grey card is a failure. Usability still counts: the content is readable at real size and the kinds are told apart at a glance.

## The card today

- 172 x 134 logical px, radius 15, on a black panel (#000), 12 px apart, five or so visible in a row. The Shelf also has a light theme (panel #f4f5f7).
- A footer line 12 px from the edges: a small source icon, the type ("Text", "PDF", "API key"), the age ("4m").
- States: hover (delete, preview and star buttons), selected (blue ring), starred (small gold star top right).
- `../concepts/shared/shelf.css` and `../concepts/1-first-light/index.html` show it drawn in HTML; `../concepts/1-first-light/img/` has pictures.

## What the app knows about each card

Text: the full text, whether it looks like code (and the language), rich text runs. Link: address, site, title, sometimes a favicon or preview picture. Colour: the hex value. File: name, extension, family (pdf, doc, sheet, slides, text, audio, video, archive, image, code, app), size. Secret: only its type (API key, password, credit card, private key, sign-in link, licence key) and when it deletes itself, never the content. All cards: the app it came from, age, starred, collection.

## The same cards in every design

1. Text, short: "Gate code is on the fridge."
2. Text, message: "Meeting moved to Thursday, 3 pm, same room."
3. Text, long: "The light in the hallway only works if you leave the kitchen door open, which nobody has ever been able to explain, and by now we would miss it."
4. Text, list: "Eggs / Lemons / Sourdough / The good butter / Something green"
5. Text, one word or number: "48 291 077"
6. Text, address: "Kanalstraat 14, 3531 CJ Utrecht"
7. Code: a short piece of CSS or JavaScript
8. Code, a command: "git push origin main"
9. Link, no preview: "How glaciers carve a valley", nps.gov
10. Link, no preview: "Sourdough, the slow way", kingarthurbaking.com
11. Colour: #E2B890, and #2F6FD6, and #1C3B34
12. File, PDF: "Boarding pass.pdf", 212 KB
13. File, sheet: "Budget 2026.xlsx", 48 KB
14. File, archive: "Photos from Lisbon.zip", 1.2 GB
15. File, audio: "Voice memo 12.m4a", 3:41
16. Secret: "API key", deletes in 26 minutes
17. Secret: "Credit card", deletes in 9 minutes
18. Picture: carina.webp (NASA), so the others can be seen next to one

## What the page shows

- First screen: the Shelf itself, open at the top of a calm desktop, with these cards at real size (you can scroll through them), so the design is judged at the size it is used. A dark / light switch.
- Below: every card larger, loose, in a beautiful arrangement, with hover and selected states working.
- Nothing else. No marketing text, no explanations beyond a few words. No logo of any other company.

## Taste

- Premium, calm, confident. Creativity in the idea and the craft, not in noise. It should make someone smile the first time and still be easy to live with on the hundredth.
- Eighteen cards next to each other must look like one family, and a text must be told from a link from a file without reading.
- The content is the hero. It stays readable at real size: body text at least 11.5 px, good contrast in both themes.
- Avoid: neon, glassmorphism, gradient text, pastel icon tiles, emoji, stock icon sets, grain over everything, anything that reads as generated.
- Real content only, no lorem ipsum. Use the picture files already here.

## Technique

- Plain HTML, CSS and JavaScript, no build step, nothing from the network, opens by double-click from disk. Fonts: only the ones in `shared/fonts` or others under the SIL Open Font License that are already on this disk inside this repository, with their licence file.
- The app draws with Slint: flat fills, linear and radial gradients, vector paths, rounded clips, images, text, opacity, transforms, simple shadows. Keep every card possible with those. No blur filters, no blend modes, no shaders in the card itself.
- Motion only on hover, on arrival and on selection, short. Respect reduced motion.
- Works at 1600 x 900, 1280 x 720 and 390 x 844.
