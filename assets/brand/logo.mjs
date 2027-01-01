// The pixel star and the tools that draw every icon and picture from it.
// No dependencies: PNG reading and writing use node's zlib.
import fs from 'node:fs';
import zlib from 'node:zlib';

const crcTable = Array.from({ length: 256 }, (_, n) => { for (let k = 0; k < 8; k++) n = n & 1 ? 0xedb88320 ^ (n >>> 1) : n >>> 1; return n >>> 0; });
const crc = b => { let c = ~0; for (const x of b) c = crcTable[(c ^ x) & 255] ^ (c >>> 8); return ~c >>> 0; };

/** `image` is { width, height, px: RGBA bytes }. An opaque picture is saved without alpha. */
export function encodePng({ width, height, px }) {
  let opaque = true;
  for (let i = 3; i < px.length; i += 4) if (px[i] !== 255) { opaque = false; break; }
  const n = opaque ? 3 : 4, row = width * n, out = Buffer.alloc((row + 1) * height), line = Buffer.alloc(row);
  let last = Buffer.alloc(row);
  for (let y = 0; y < height; y++) {
    const cur = Buffer.alloc(row);
    for (let x = 0; x < width; x++) for (let c = 0; c < n; c++) cur[x * n + c] = px[(y * width + x) * 4 + c];
    let best = Infinity;
    for (let f = 0; f < 5; f++) {
      let sum = 0;
      for (let i = 0; i < row; i++) {
        const a = i >= n ? cur[i - n] : 0, up = last[i], c = i >= n ? last[i - n] : 0;
        const p = a + up - c, pa = Math.abs(p - a), pb = Math.abs(p - up), pc = Math.abs(p - c);
        const v = (cur[i] - (f === 0 ? 0 : f === 1 ? a : f === 2 ? up : f === 3 ? (a + up) >> 1 : pa <= pb && pa <= pc ? a : pb <= pc ? up : c)) & 255;
        line[i] = v; sum += v < 128 ? v : 256 - v;
      }
      if (sum < best) { best = sum; out[y * (row + 1)] = f; line.copy(out, y * (row + 1) + 1); }
    }
    last = cur;
  }
  const chunk = (type, data) => {
    const b = Buffer.alloc(data.length + 12);
    b.writeUInt32BE(data.length, 0); b.write(type, 4, 'latin1'); data.copy(b, 8);
    b.writeUInt32BE(crc(b.subarray(4, data.length + 8)), data.length + 8);
    return b;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0); head.writeUInt32BE(height, 4); head[8] = 8; head[9] = opaque ? 2 : 6;
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', head), chunk('IDAT', zlib.deflateSync(out, { level: 9 })), chunk('IEND', Buffer.alloc(0))]);
}

/** The paper the star lies on, and its ink. */
export const PAPER = [0xf3, 0xf1, 0xee], INK = [0x0a, 0x0a, 0x0a];

/** The star: 12 x 12 pixels, the owner's picture of 2027-01-02 with blue for its yellow. Dots are paper. */
export const STAR = `
  ...... ...... ...... ...... ...... ...... ...... ...... ...... f79ccb fc699f f2e8e5
  ...... ...... ...... ...... d1eac1 8fc766 d9d5c5 ...... f89ecb fd4b8e fb3a5d f4e0de
  ...... ...... ...... ...... cfdcb8 c6a99f ecb5ce f4a9cf fc498c ff3559 f5bbbd ......
  ...... ...... ...... ...... e6cfd3 f08cc4 fc77bb ff4689 ff2e53 f3acae ...... ......
  dfedd3 73da4a a4c983 e0c4ca f5afd7 ff69ba fe4689 fe2d4c f59799 f2e1d9 e6edf2 e0eaf1
  e1ebd4 9bc676 caa6a2 f389c3 0a0a0a ffffff fe2e4e 0a0a0a ffffff fb6c29 7cc4ec 5fb4e6
  ...... ...... f2a4d0 ff69b7 fc4484 fd2d4c fd2e2d fa472a fa6d2c ff8a3d 98d1f0 7cc4ec
  f1dfe6 f594c9 ff65b5 fe4282 fb2c49 fe2e2d fb4928 fb702b f8a232 98d1f0 cfe5f0 eaf0f1
  f8b5da ff66b5 f95c93 f87287 fc302b fa644d f2d3c4 f3a874 7cc4ec 5fb4e6 5fb4e6 ......
  f0e9ea f4c1d3 f2ece8 f9776f fc4928 f7a989 ...... ...... cfe5f0 7cc4ec 98d1f0 ......
  ...... ...... f4eee8 f95732 fb732e f1dfcb ...... ...... ...... ...... ...... ......
  ...... ...... f2ccbb fc732e f3a946 ...... ...... ...... ...... ...... ...... ......
`.trim().split('\n').map(row => row.trim().split(' ').map(c => c[0] === '.' ? null : [0, 2, 4].map(i => parseInt(c.slice(i, i + 2), 16))));
export const CELLS = STAR.length;

/** Whole pixels (halves in the smallest sizes) keep the star's squares sharp. */
const cellFor = size => { const c = size / 14.8; return c >= 2.8 ? Math.round(c) : Math.max(1, Math.round(c * 2) / 2); };

/** The colour of the star at a point, or null next to it. The star is centred in a square of `size`. */
const starAt = (size, cell) => {
  const from = (size - cell * CELLS) / 2;
  return (x, y) => STAR[Math.floor((y - from) / cell)]?.[Math.floor((x - from) / cell)] ?? null;
};

/** The icon: the star on its paper tile. `margin` is a share of the canvas on every side. */
export function icon(size, margin = 0, samples = 4) {
  const half = size / 2, r = half * (1 - margin * 2), star = starAt(size, cellFor(r * 2));
  return draw(size, size, (x, y) => {
    const u = Math.abs(x - half) / r, v = Math.abs(y - half) / r;
    return u ** 5 + v ** 5 <= 1 ? [...(star(x, y) ?? PAPER), 1] : [0, 0, 0, 0];
  }, samples);
}

/** Paper to the edges, for systems that cut the shape themselves. `inside` limits it, in -1..1. */
export function square(size, cell = cellFor(size), inside = () => true) {
  const star = starAt(size, cell), half = size / 2;
  return draw(size, size, (x, y) => inside((x - half) / half, (y - half) / half) ? [...(star(x, y) ?? PAPER), 1] : [0, 0, 0, 0], 4);
}

/** Only the star, for a paper background drawn by something else. */
export function star(size) {
  const at = starAt(size, size / CELLS);
  return draw(size, size, (x, y) => { const c = at(x, y); return c ? [...c, 1] : [0, 0, 0, 0]; }, 1);
}

/** The star for a light page: the paper mixed into its faded squares becomes see-through. */
export function bareStar() {
  return draw(CELLS, CELLS, (x, y) => {
    const c = STAR[Math.floor(y)][Math.floor(x)];
    if (!c) return [0, 0, 0, 0];
    if (c.every(v => v > 250) || c.every(v => v < 20)) return [...c, 1];
    const ink = Math.min(1, Math.max(Math.max(...c.map((v, i) => PAPER[i] - v)) / 150, (Math.max(...c) - Math.min(...c)) / 118));
    return [...c.map((v, i) => Math.max(0, Math.min(255, PAPER[i] + (v - PAPER[i]) / ink))), ink];
  }, 1);
}

/** The star on a wide paper plate with room for the name at its right. */
export function plate(width, height, radius, cell) {
  const top = (height - cell * CELLS) / 2;
  return (x, y) => {
    const dx = Math.max(0, radius - Math.min(x, width - x)), dy = Math.max(0, radius - Math.min(y, height - y));
    if (Math.hypot(dx, dy) > radius) return [0, 0, 0, 0];
    return [...(STAR[Math.floor((y - top) / cell)]?.[Math.floor((x - top) / cell)] ?? PAPER), 1];
  };
}

/** Draws `shade(x, y)` → [r, g, b, a 0..1] with `n`×`n` samples a pixel. */
export function draw(width, height, shade, n = 4) {
  const px = Buffer.alloc(width * height * 4);
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    let r = 0, g = 0, b = 0, a = 0;
    for (let j = 0; j < n; j++) for (let i = 0; i < n; i++) {
      const s = shade(x + (i + 0.5) / n, y + (j + 0.5) / n);
      r += s[0] * s[3]; g += s[1] * s[3]; b += s[2] * s[3]; a += s[3];
    }
    if (a > 0) px.set([Math.round(r / a), Math.round(g / a), Math.round(b / a), Math.round(a / (n * n) * 255)], (y * width + x) * 4);
  }
  return { width, height, px };
}

/** The outlines of an SVG file with one path of M, L, Q and Z. */
export function loadOutline(file) {
  const svg = fs.readFileSync(file, 'utf8'), [, , width, height] = svg.match(/viewBox="([^"]+)"/)[1].split(' ').map(Number);
  return { d: svg.match(/ d="([^"]+)"/)[1], width, height };
}

/** Draws outlines in one colour over an image, scaled and moved. */
export function overlay(image, outline, scale, left, top, color, samples = 8) {
  const lines = [];
  let start, at;
  for (const [, letter, numbers] of outline.d.matchAll(/([MLQZ])([^MLQZ]*)/g)) {
    const n = (numbers.match(/-?[\d.]+/g) ?? []).map((v, i) => (i % 2 ? top : left) + v * scale);
    const to = (x, y) => { lines.push([...at, x, y]); at = [x, y]; };
    if (letter === 'M') start = at = n;
    else if (letter === 'L') to(...n);
    else if (letter === 'Z') to(...start);
    else {
      const [x0, y0] = at;
      for (let i = 1; i <= 12; i++) { const t = i / 12, s = 1 - t; to(s * s * x0 + 2 * s * t * n[0] + t * t * n[2], s * s * y0 + 2 * s * t * n[1] + t * t * n[3]); }
    }
  }
  const cover = new Float32Array(image.width * image.height);
  for (let row = 0; row < image.height * samples; row++) {
    const y = (row + 0.5) / samples, hits = [];
    for (const [x0, y0, x1, y1] of lines) if ((y0 <= y) !== (y1 <= y)) hits.push([x0 + (y - y0) / (y1 - y0) * (x1 - x0), y1 > y0 ? 1 : -1]);
    hits.sort((a, b) => a[0] - b[0]);
    for (let i = 0, wind = 0; i + 1 < hits.length; i++) {
      wind += hits[i][1];
      if (!wind) continue;
      const [from, to] = [Math.max(0, hits[i][0]), Math.min(image.width, hits[i + 1][0])];
      for (let x = Math.floor(from); x < to; x++) cover[Math.floor(y) * image.width + x] += (Math.min(to, x + 1) - Math.max(from, x)) / samples;
    }
  }
  const ink = [...color, 255];
  cover.forEach((c, i) => {
    if (c > 0) for (let k = 0; k < 4; k++) image.px[i * 4 + k] = Math.round(image.px[i * 4 + k] + (ink[k] - image.px[i * 4 + k]) * Math.min(1, c));
  });
  return image;
}
