// Draws every logo file of all apps from slipstream-logo-source.png and slipstream-wordmark.svg.
// Run from anywhere: node assets/brand/generate-icons.mjs
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { draw, encodePng, icon, loadLogo, loadOutline, overlay, plate, risingGlow } from './logo.mjs';

const here = path.dirname(fileURLToPath(import.meta.url)), root = path.join(here, '../..');
const logo = loadLogo(path.join(here, 'slipstream-logo-source.png'));
const word = loadOutline(path.join(here, 'slipstream-wordmark.svg'));
const save = (file, data) => {
  const to = path.join(root, file);
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.writeFileSync(to, data?.px ? encodePng(data) : data);
  console.log(file);
};
const brand = 'assets/brand/', res = 'android/app/src/main/res/';

// ---- Shared pictures, Windows, macOS and Linux
for (const size of [1024, 192, 64]) save(`${brand}slipstream-icon-${size}.png`, icon(logo, size, 0, size > 500 ? 4 : 8));
save('tools/shelf-playground/slipstream-icon.png', icon(logo, 64, 0, 8));
// Apple's icons keep a margin around their shape.
save(`${brand}slipstream-icon-macos-1024.png`, icon(logo, 1024, 100 / 1024));

const frames = [16, 20, 24, 32, 40, 48, 64, 256].map(size => icon(logo, size, 0, 8));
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

// ---- The gradient with the name on it
const named = (width, height, radius, wordWidth) => {
  const scale = wordWidth / word.width, image = draw(width, height, plate(logo, width, height, radius));
  return overlay(image, word, scale, (width - wordWidth) / 2, height * 0.45 - word.height * 0.42 * scale);
};
save(`${brand}slipstream-banner.png`, named(1280, 480, 160, 880));

// ---- iPhone: the system cuts the corners, so the picture fills its square
const fill = (size, reach = 1) => draw(size, size, (x, y) => [...logo.color((x / size * 2 - 1) * reach, (y / size * 2 - 1) * reach), 1], 2);
save('ios/Assets.xcassets/AppIcon.appiconset/AppIcon.png', fill(1024));

// ---- Android
const xml = '<?xml version="1.0" encoding="utf-8"?>\n<!-- Written by assets/brand/generate-icons.mjs -->\n';
const vector = (size, view, body) => `${xml}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="${size}dp"
    android:height="${size}dp"
    android:viewportWidth="${view}"
    android:viewportHeight="${view}">
${body}</vector>
`;
const hex = (color, alpha = 1) => '#' + [alpha * 255, ...color].map(v => Math.round(v).toString(16).padStart(2, '0')).join('').toUpperCase();
const shape = (d, from, to, stops, extra = '') => `    <path android:pathData="${d}"${extra}>
        <aapt:attr name="android:fillColor">
            <gradient android:type="linear" android:startX="0" android:startY="${from}" android:endX="0" android:endY="${to}">
${stops.map(([at, color]) => `                <item android:offset="${at}" android:color="${color}" />`).join('\n')}
            </gradient>
        </aapt:attr>
    </path>
`;
const n = v => +v.toFixed(2);

// Launchers show the middle 72 of 108 dp and may slide the rest into view.
save(`${res}mipmap-xxxhdpi/ic_launcher_background.png`, fill(432, 1.5));
save(`${res}mipmap-anydpi-v26/ic_launcher.xml`, adaptive());
save(`${res}mipmap-anydpi-v26/ic_launcher_round.xml`, adaptive());
function adaptive() {
  return `${xml}<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@mipmap/ic_launcher_background" />
    <foreground android:drawable="@android:color/transparent" />
    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />
</adaptive-icon>
`;
}
for (const [density, size] of [['mdpi', 48], ['hdpi', 72], ['xhdpi', 96], ['xxhdpi', 144], ['xxxhdpi', 192]]) {
  save(`${res}mipmap-${density}/ic_launcher.png`, icon(logo, size, 0.03, 8));
  const half = size / 2;
  save(`${res}mipmap-${density}/ic_launcher_round.png`, draw(size, size, (x, y) => {
    const u = (x - half) / half / 0.96, v = (y - half) / half / 0.96;
    return Math.hypot(u, v) <= 1 ? [...logo.color(u, v), 1] : [0, 0, 0, 0];
  }, 8));
}
save(`${res}drawable-nodpi/slipstream_logo.png`, icon(logo, 128, 0, 8));

// Where Android allows one colour only, the gradient becomes one of transparency.
const outline = (middle, half) => {
  const points = Array.from({ length: 48 }, (_, i) => { const a = i / 48 * 2 * Math.PI, r = logo.edge(a) * half; return `${n(middle + Math.cos(a) * r)},${n(middle + Math.sin(a) * r)}`; });
  return `M${points.join('L')}Z`;
};
const fade = low => [[0, low], [0.3, low + 0.06], [0.52, 0.62], [0.72, 0.9], [1, 1]].map(([at, alpha]) => [at, hex([255, 255, 255], alpha)]);
save(`${res}drawable/ic_launcher_monochrome.xml`, vector(108, 108, shape(outline(54, 23), 31, 77, fade(0.22))));
save(`${res}drawable/ic_stat.xml`, vector(24, 24, shape(outline(12, 10), 2, 22, fade(0.28))));

// Phone splash "Rising glow" strip (360x360, only the bottom glow height, pure black at top,
// ±1 triangular dithering against banding) + crisp white wordmark for Android and iPhone.
{
  const glowPng = encodePng(risingGlow(logo, 360, 360));
  save(`${res}drawable-nodpi/splash_glow.png`, glowPng);

  const wordXml = `${xml}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="240dp"
    android:height="${n(240 * word.height / word.width)}dp"
    android:viewportWidth="${word.width}"
    android:viewportHeight="${word.height}">
    <path
        android:fillColor="#FFFFFFFF"
        android:pathData="${word.d}" />
</vector>
`;
  save(`${res}drawable/splash_wordmark.xml`, wordXml);

  const wmW = 720, wmH = Math.ceil(wmW * word.height / word.width);
  const wmImg = { width: wmW, height: wmH, px: Buffer.alloc(wmW * wmH * 4) };
  overlay(wmImg, word, wmW / word.width, 0, 0, 8);
  const wmPng = encodePng(wmImg);

  const imageset = filename => JSON.stringify({
    images: [{ filename, idiom: 'universal' }],
    info: { author: 'xcode', version: 1 },
  }, null, 2) + '\n';
  save('ios/Assets.xcassets/SplashGlow.imageset/SplashGlow.png', glowPng);
  save('ios/Assets.xcassets/SplashGlow.imageset/Contents.json', imageset('SplashGlow.png'));
  save('ios/Assets.xcassets/SplashWordmark.imageset/SplashWordmark.png', wmPng);
  save('ios/Assets.xcassets/SplashWordmark.imageset/Contents.json', imageset('SplashWordmark.png'));
}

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
    put(named(210, 78, 26, 144));
  });
  save(`${brand}slipstream-icon-contact-sheet.png`, sheet);
}
