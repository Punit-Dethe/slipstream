// The page the browser shows after signing in with Google: Perch lights up pixel by pixel.
// And perch-24.png: the same happy face, two pixels a square, for the notice of a new version.
//   node assets/brand/page.mjs     (needs ffmpeg)
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
const at = (path) => fileURLToPath(new URL(path, import.meta.url));
const SIDE = 12;
const star = execFileSync("ffmpeg", ["-v", "error", "-i", at("slipstream-star-12.png"), "-f", "rawvideo", "-pix_fmt", "rgba", "-"]);
const icon = readFileSync(at("slipstream-icon-64.png")).toString("base64");
const round = (n) => +n.toFixed(2);
let seed = 7;
const chance = () => ((seed = (seed * 48271) % 2147483647) / 2147483647);

// The logo looks to the side; here the face is drawn on top, so its eyes take the colours around them.
const eye = (i) => star[i + 3] > 250 && (Math.max(...star.subarray(i, i + 3)) < 60 || Math.min(...star.subarray(i, i + 3)) > 235);
const around = (x, y) => {
    const near = [];
    for (let dy = -1; dy < 2; dy++) for (let dx = -1; dx < 2; dx++) {
        const i = ((y + dy) * SIDE + x + dx) * 4;
        if (star[i + 3] > 250 && !eye(i)) near.push(star.subarray(i, i + 3));
    }
    return [0, 1, 2].map((c) => near.reduce((sum, n) => sum + n[c], 0) / near.length);
};

// From the middle outwards, a little out of order. A hair wider than one, or lines show between them.
const pixels = [];
for (let y = 0; y < SIDE; y++) for (let x = 0; x < SIDE; x++) {
    const i = (y * SIDE + x) * 4, a = star[i + 3];
    if (!a) continue;
    const on = (eye(i) ? around(x, y) : [...star.subarray(i, i + 3)]).map((c) => Math.round((c * a + 255 * (255 - a)) / 255));
    const wait = round(0.15 + 0.85 * ((Math.hypot(x - 5.5, y - 5.5) / 8) * 0.85 + chance() * 0.15));
    pixels.push(`<rect x="${x}" y="${y}" fill="#${on.map((c) => c.toString(16).padStart(2, "0")).join("")}" style="--t:${wait}s"/>`);
}
const part = (fill) => ([x, y, w, h]) => `<path fill="${fill}" d="M${x} ${y}h${w}v${h}h-${w}z"/>`;
const ink = part("#16141a"), white = part("#fff");
const smile = [[5, 6.5, 0.5, 0.5], [5.5, 7, 1, 0.5], [6.5, 6.5, 0.5, 0.5]].map(ink).join("");
const open = [[4, 4.5, 1, 1.5], [7, 4.5, 1, 1.5]].map(ink).join("") + [[4.5, 4.5, 0.5, 0.5], [7.5, 4.5, 0.5, 0.5]].map(white).join("");
const happy = [[3.5, 5.5, 0.5, 0.5], [4, 5, 1, 0.5], [5, 5.5, 0.5, 0.5], [6.5, 5.5, 0.5, 0.5], [7, 5, 1, 0.5], [8, 5.5, 0.5, 0.5]].map(ink).join("");
const laugh = [[5, 6.5, 2, 0.5], [5.5, 7, 1, 0.5]].map(ink).join("");
const shut = [[3.75, 5.5, 1.5, 0.5], [6.75, 5.5, 1.5, 0.5]].map(ink).join("");
const small = ink([5.5, 6.75, 1, 0.5]);

const happy24 = Buffer.alloc(24 * 24 * 4);
for (let y = 0; y < 24; y++) for (let x = 0; x < 24; x++) {
    const i = ((y >> 1) * SIDE + (x >> 1)) * 4;
    happy24.set([...(star[i + 3] && eye(i) ? around(x >> 1, y >> 1) : star.subarray(i, i + 3)), star[i + 3]], (y * 24 + x) * 4);
}
const draw = (color) => ([x, y, w, h]) => {
    for (let b = y * 2; b < (y + h) * 2; b++) for (let a = x * 2; a < (x + w) * 2; a++) happy24.set([...color, 255], (b * 24 + a) * 4);
};
[[5, 6.5, 0.5, 0.5], [5.5, 7, 1, 0.5], [6.5, 6.5, 0.5, 0.5], [4, 4.5, 1, 1.5], [7, 4.5, 1, 1.5]].forEach(draw([22, 20, 26]));
[[4.5, 4.5, 0.5, 0.5], [7.5, 4.5, 0.5, 0.5]].forEach(draw([255, 255, 255]));
execFileSync("ffmpeg", ["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "24x24", "-i", "-", at("perch-24.png")], { input: happy24 });

const colors = ["#ff69ba", "#fe2d4c", "#fa8232", "#5fb4e6", "#73da4a"];
const papers = Array.from({ length: 18 }, (_, i) => {
    const way = (i / 17 - 0.5) * 2.5, far = 110 + 90 * chance();
    return `<i style="--x:${Math.round(Math.sin(way) * far)}px;--y:${Math.round(-Math.cos(way) * far)}px;--s:${Math.round(6 + 6 * chance())}px;--c:${colors[i % 5]};--t:${round(1.3 + 0.12 * chance())}s"></i>`;
}).join("");

writeFileSync(at("../../crates/cloudwind-agent/src/cloud/drive/signed_in.html"), `<!doctype html>
<html lang="en" class="{class}">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width">
<meta name="color-scheme" content="light dark">
<title>Perch</title>
<link rel="icon" href="data:image/png;base64,${icon}">
<!-- Made by assets/brand/page.mjs -->
<style>
body{margin:0;min-height:100vh;display:grid;place-content:center;justify-items:center;text-align:center;background:#fff;color:#0c0c0d;font-family:"Segoe UI Variable Display","Segoe UI",-apple-system,BlinkMacSystemFont,Inter,Ubuntu,sans-serif}
.perch{position:relative;width:184px;height:184px;animation:float 3.6s ease-in-out 1.6s infinite}
svg{width:100%;height:100%;display:block;overflow:visible;animation:hop .62s ease-in-out 1.25s}
rect{width:1.02px;height:1.02px;transform-box:fill-box;transform-origin:center;animation:lit .3s cubic-bezier(.3,1.6,.6,1) var(--t) backwards}
.face{animation:here .12s linear 1.12s backwards}
.open{opacity:0;animation:here .01s linear 3.2s forwards}
.joy{animation:gone .01s linear 3.2s forwards}
.eyes{transform-origin:6px 5.5px;animation:blink 4.2s linear 4s infinite}
i{position:absolute;left:50%;top:50%;width:var(--s);height:var(--s);margin:calc(var(--s)/-2);background:var(--c);opacity:0;animation:fly 1.5s cubic-bezier(.15,.7,.4,1) var(--t)}
h1{margin:34px 0 0;font-size:38px;font-weight:650;letter-spacing:-1.1px;animation:rise .5s cubic-bezier(.16,1,.3,1) .9s backwards}
p{margin:10px 24px 0;font-size:16px;line-height:1.5;color:#5f5f66;animation:rise .5s cubic-bezier(.16,1,.3,1) 1s backwards}
.no svg{animation:none}.no i,.no .joy,.no .open,.yes .sad{display:none}.no rect{opacity:.55}
@keyframes lit{from{transform:scale(0);opacity:0}}
@keyframes here{from{opacity:0}to{opacity:1}}
@keyframes gone{to{opacity:0}}
@keyframes blink{0%,96%,100%{transform:none}98%{transform:scaleY(.15)}}
@keyframes hop{0%,100%{transform:none}18%{transform:translateY(5px) scale(1.06,.92)}52%{transform:translateY(-30px) scale(.97,1.05)}82%{transform:translateY(3px) scale(1.04,.95)}}
@keyframes float{50%{transform:translateY(-7px)}}
@keyframes fly{0%{opacity:0;transform:none}8%{opacity:1}60%{opacity:1}100%{opacity:0;transform:translate(var(--x),calc(var(--y) + 70px)) rotate(200deg) scale(.6)}50%{transform:translate(calc(var(--x)*.85),var(--y)) rotate(110deg)}}
@keyframes rise{from{opacity:0;transform:translateY(9px)}}
@media (prefers-color-scheme:dark){body{background:#0c0c0d;color:#f5f5f7}p{color:#a1a1a8}.perch{padding:26px;width:150px;height:150px;border-radius:44px;background:#fff}i{z-index:-1}}
@media (prefers-reduced-motion:reduce){*{animation-duration:.01s!important;animation-delay:0s!important;animation-iteration-count:1!important}i{display:none}}
</style>
<main>
<div style="display:grid;justify-items:center"><div class="perch">${papers}<svg viewBox="0 0 12 12" aria-hidden="true">${pixels.join("")}<g class="face"><g class="joy">${happy}${laugh}</g><g class="open"><g class="eyes">${open}</g>${smile}</g><g class="sad">${shut}${small}</g></g></svg></div></div>
<h1>{title}</h1>
<p>{line}</p>
</main>
`);
