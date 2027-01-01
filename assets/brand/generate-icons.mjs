// Draws every logo file of all apps from the star in logo.mjs and wordmark.svg.
// Run from anywhere: node assets/brand/generate-icons.mjs
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { CELLS, INK, PAPER, STAR, bareStar, draw, encodePng, icon, loadOutline, overlay, plate, square, star } from './logo.mjs';

const here = path.dirname(fileURLToPath(import.meta.url)), root = path.join(here, '../..');
const word = loadOutline(path.join(here, 'wordmark.svg'));
const save = (file, data) => {
  const to = path.join(root, file);
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.writeFileSync(to, data?.px ? encodePng(data) : data);
  console.log(file);
};
const brand = 'assets/brand/', res = 'android/app/src/main/res/';
const rgb = color => '#' + color.map(v => v.toString(16).padStart(2, '0')).join('').toUpperCase();
const cells = STAR.flatMap((row, y) => row.flatMap((color, x) => color ? [{ x, y, color }] : []));

// ---- Shared pictures, Windows, macOS and Linux
save(`${brand}slipstream-star.svg`, `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${CELLS} ${CELLS}" shape-rendering="crispEdges">
${cells.map(({ x, y, color }) => `<rect x="${x}" y="${y}" width="1" height="1" fill="${rgb(color)}"/>`).join('\n')}
</svg>
`);
for (const size of [1024, 192, 64]) save(`${brand}slipstream-icon-${size}.png`, icon(size, 0, size > 500 ? 4 : 8));
save('tools/shelf-playground/slipstream-icon.png', icon(64, 0, 8));
// One pixel a square, without the paper: src/brand.rs of the desktop app enlarges it.
save(`${brand}slipstream-star-12.png`, bareStar());
// Apple's icons keep a margin around their shape.
save(`${brand}slipstream-icon-macos-1024.png`, icon(1024, 100 / 1024));

const frames = [16, 20, 24, 32, 40, 48, 64, 256].map(size => icon(size, 0, 8));
save(`${brand}slipstream.ico`, ico(frames));

function ico(images) {
  const head = Buffer.alloc(6 + images.length * 16), bodies = images.map(bitmap);
  head.writeUInt16LE(1, 2); head.writeUInt16LE(images.length, 4);
  let at = head.length;
  images.forEach(({ width }, i) => {
    const o = 6 + i * 16;
    head[o] = head[o + 1] = width & 255;
    head.writeUInt16LE(1, o + 4); head.writeUInt16LE(32, o + 6);
    head.writeUInt32LE(bodies[i].length, o + 8); head.writeUInt32LE(at, o + 12);
    at += bodies[i].length;
  });
  return Buffer.concat([head, ...bodies]);
}

/** A frame of an .ico: a bitmap, or a PNG for the large one. */
function bitmap(image) {
  const { width: n, px } = image;
  if (n >= 256) return encodePng(image);
  const head = Buffer.alloc(40), body = Buffer.alloc(n * n * 4), mask = Buffer.alloc(Math.ceil(n / 32) * 4 * n);
  head.writeUInt32LE(40, 0); head.writeInt32LE(n, 4); head.writeInt32LE(n * 2, 8);
  head.writeUInt16LE(1, 12); head.writeUInt16LE(32, 14); head.writeUInt32LE(body.length + mask.length, 20);
  for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) {
    const from = ((n - 1 - y) * n + x) * 4, to = (y * n + x) * 4;
    body[to] = px[from + 2]; body[to + 1] = px[from + 1]; body[to + 2] = px[from]; body[to + 3] = px[from + 3];
    if (!px[from + 3]) mask[y * Math.ceil(n / 32) * 4 + (x >> 3)] |= 128 >> (x & 7);
  }
  return Buffer.concat([head, body, mask]);
}

// ---- The star with the name at its right
const named = (height, radius, cell) => {
  const top = (height - cell * CELLS) / 2, left = top + cell * (CELLS + 2), scale = cell * 6.6 / word.height;
  const width = 2 * Math.round((left + word.width * scale + top * 1.35) / 2);
  return overlay(draw(width, height, plate(width, height, radius, cell)), word, scale, left, (height - word.height * scale) / 2, INK);
};
save(`${brand}slipstream-banner.png`, named(360, 96, 18));

// ---- iPhone: the system cuts the corners, so the paper fills its square
save('ios/Assets.xcassets/AppIcon.appiconset/AppIcon.png', square(1024, 66));
{
  const set = 'ios/Assets.xcassets/SplashStar.imageset/', images = [1, 2, 3].map(n => ({ filename: `SplashStar@${n}x.png`, idiom: 'universal', scale: `${n}x` }));
  images.forEach(({ filename }, i) => save(set + filename, star(96 * (i + 1))));
  save(`${set}Contents.json`, JSON.stringify({ images, info: { author: 'xcode', version: 1 } }, null, 2) + '\n');
}

// ---- Android
const xml = '<?xml version="1.0" encoding="utf-8"?>\n<!-- Written by assets/brand/generate-icons.mjs -->\n';
const vector = (size, body) => `${xml}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="${size}dp"
    android:height="${size}dp"
    android:viewportWidth="${size}"
    android:viewportHeight="${size}">
${body}</vector>
`;
const n = v => +v.toFixed(2);
/** A square that reaches a little under its right and lower neighbours, so no hairline shows between them. */
const box = (size, cell, x, y, wide = 1) => {
  const from = (size - cell * CELLS) / 2, lap = cell * 0.02;
  return `M${n(from + x * cell)},${n(from + y * cell)}h${n(cell * wide + lap)}v${n(cell + lap)}h-${n(cell * wide + lap)}z`;
};
const colored = (size, cell) => vector(size, cells.map(({ x, y, color }) => `    <path android:fillColor="${rgb(color)}" android:pathData="${box(size, cell, x, y)}" />\n`).join(''));

// Launchers show the middle 72 of 108 dp. The start screen shows the star alone.
save(`${res}drawable/ic_launcher_foreground.xml`, colored(108, 4));
save(`${res}drawable/splash_star.xml`, colored(288, 8));
save(`${res}values/brand_colors.xml`, `${xml}<resources>
    <color name="brand_paper">${rgb(PAPER)}</color>
</resources>
`);
for (const name of ['ic_launcher', 'ic_launcher_round']) save(`${res}mipmap-anydpi-v26/${name}.xml`, `${xml}<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@color/brand_paper" />
    <foreground android:drawable="@drawable/ic_launcher_foreground" />
    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />
</adaptive-icon>
`);
for (const [density, size] of [['mdpi', 48], ['hdpi', 72], ['xhdpi', 96], ['xxhdpi', 144], ['xxxhdpi', 192]]) {
  save(`${res}mipmap-${density}/ic_launcher.png`, icon(size, 0.03, 8));
  save(`${res}mipmap-${density}/ic_launcher_round.png`, square(size, size / 18, (u, v) => Math.hypot(u, v) <= 0.96));
}
save(`${res}drawable-nodpi/slipstream_logo.png`, icon(128, 0, 8));

// Where Android allows one colour only, pixels turn into noise: the same star in one smooth shape, with its eyes open.
const SMOOTH = 'M 19.6 1.9 c 1.5 0.4 2.2 1.9 1.6 3.3 l -2 4.1 c -0.2 0.5 0 0.9 0.5 1 l 1.7 0.3 c 1.4 0.3 2.2 1.5 2 2.8 -0.2 1.3 -1.3 2.2 -2.7 2.2 h -0.3 c -0.5 0 -0.7 0.5 -0.5 0.9 l 0.5 1 c 0.6 1.3 0.1 2.7 -1.1 3.3 -1 0.5 -2.1 0.3 -2.9 -0.5 l -2.2 -2.1 c -0.5 -0.5 -1.2 -0.3 -1.5 0.3 l -1.4 2.7 c -0.7 1.3 -2.2 1.8 -3.5 1.1 -1.2 -0.6 -1.7 -2 -1.2 -3.3 l 0.6 -1.5 c 0.2 -0.5 -0.2 -1 -0.8 -0.9 l -2.3 0.3 c -1.4 0.2 -2.7 -0.7 -2.9 -2.1 -0.2 -1.3 0.6 -2.5 1.9 -2.9 l 1.3 -0.4 c 0.5 -0.2 0.6 -0.7 0.2 -1.1 l -1 -0.9 c -1 -0.9 -1.2 -2.3 -0.4 -3.3 0.8 -1.1 2.2 -1.3 3.3 -0.5 l 1 0.7 c 0.4 0.3 0.9 0.1 1 -0.4 l 0.1 -0.5 C 8.9 4.2 10 3.2 11.3 3.4 c 1 0.1 1.8 0.9 2 1.9 0.1 0.5 0.7 0.7 1.1 0.3 l 2.5 -2.8 c 0.7 -0.8 1.7 -1.1 2.7 -0.9 z M 9.3 9.9 a 1.15 1.15 0 0 0 -1.15 1.15 v 1.3 a 1.15 1.15 0 0 0 2.3 0 v -1.3 A 1.15 1.15 0 0 0 9.3 9.9 z m 4.9 0 a 1.15 1.15 0 0 0 -1.15 1.15 v 1.3 a 1.15 1.15 0 0 0 2.3 0 v -1.3 A 1.15 1.15 0 0 0 14.2 9.9 z';
const single = (size, scale) => vector(size, `    <group android:scaleX="${scale}" android:scaleY="${scale}" android:translateX="${size / 2 - 12 * scale}" android:translateY="${size / 2 - 12 * scale}">
        <path android:fillColor="#FFFFFFFF" android:fillType="evenOdd" android:pathData="${SMOOTH}" />
    </group>\n`);
save(`${res}drawable/ic_launcher_monochrome.xml`, single(108, 2));
save(`${res}drawable/ic_stat.xml`, single(24, 1));

// ---- One look at everything
{
  const sizes = frames.map(f => f.width).filter(s => s <= 64), width = 760, row = 96, sheet = { width, height: row * 3, px: Buffer.alloc(width * row * 3 * 4) };
  [[32, 32, 32], [243, 243, 243], [255, 255, 255]].forEach((back, r) => {
    for (let y = 0; y < row; y++) for (let x = 0; x < width; x++) sheet.px.set([...back, 255], ((r * row + y) * width + x) * 4);
    let x = 24;
    const put = image => {
      for (let j = 0; j < image.height; j++) for (let i = 0; i < image.width; i++) {
        const from = (j * image.width + i) * 4, a = image.px[from + 3] / 255, to = ((r * row + ((row - image.height) >> 1) + j) * width + x + i) * 4;
        for (let c = 0; c < 3; c++) sheet.px[to + c] = Math.round(sheet.px[to + c] * (1 - a) + image.px[from + c] * a);
      }
      x += image.width + 22;
    };
    for (const size of sizes) put(frames.find(f => f.width === size));
    put(named(84, 24, 5));
  });
  save(`${brand}slipstream-icon-contact-sheet.png`, sheet);
}
