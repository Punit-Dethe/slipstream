// The Slipstream gradient as a function: every icon and picture is drawn from it.
// No dependencies: PNG reading and writing use node's zlib.
import fs from 'node:fs';
import zlib from 'node:zlib';

export function decodePng(file) {
  const b = fs.readFileSync(file);
  let at = 8, width, height, channels;
  const parts = [];
  while (at < b.length) {
    const size = b.readUInt32BE(at), type = b.toString('latin1', at + 4, at + 8), data = b.subarray(at + 8, at + 8 + size);
    if (type === 'IHDR') {
      width = data.readUInt32BE(0); height = data.readUInt32BE(4);
      channels = { 2: 3, 6: 4 }[data[9]];
      if (data[8] !== 8 || !channels || data[12]) throw new Error(`${file}: only 8-bit RGB or RGBA without interlacing`);
    } else if (type === 'IDAT') parts.push(data);
    at += size + 12;
  }
  const raw = zlib.inflateSync(Buffer.concat(parts)), row = width * channels, px = Buffer.alloc(row * height);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (row + 1)];
    for (let i = 0; i < row; i++) {
      const o = y * row + i, a = i >= channels ? px[o - channels] : 0, up = y ? px[o - row] : 0, c = y && i >= channels ? px[o - row - channels] : 0;
      const p = a + up - c, pa = Math.abs(p - a), pb = Math.abs(p - up), pc = Math.abs(p - c);
      const guess = [0, a, up, (a + up) >> 1, pa <= pb && pa <= pc ? a : pb <= pc ? up : c][filter];
      px[o] = raw[y * (row + 1) + 1 + i] + guess;
    }
  }
  return { width, height, channels, px };
}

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

/** Pixels this close to the source's edge are dirt from the background remover. */
const TRIM = 5;

/**
 * Reads the source picture and returns
 * - edge(angle): the logo's radius in that direction, 1 = half of the canvas;
 * - color(u, v): [r, g, b] at a point, both -1..1. Outside the logo it is the
 *   colour of the nearest edge, so the gradient can also fill a square.
 */
export function loadLogo(file) {
  const { width: w, height: h, px, channels } = decodePng(file);
  if (channels !== 4) throw new Error('the source needs a transparent background');
  const alpha = (x, y) => x < 0 || y < 0 || x >= w || y >= h ? 0 : px[(y * w + x) * 4 + 3];
  const between = (get, x, y) => {
    const x0 = Math.floor(x), y0 = Math.floor(y), fx = x - x0, fy = y - y0;
    return (get(x0, y0) * (1 - fx) + get(x0 + 1, y0) * fx) * (1 - fy) + (get(x0, y0 + 1) * (1 - fx) + get(x0 + 1, y0 + 1) * fx) * fy;
  };
  const span = (line, size) => { let a = 0, b = size - 1; while (line(a) < 128) a++; while (line(b) < 128) b--; return [a, b]; };
  const [left, right] = span(x => alpha(x, h >> 1), w), [top, bottom] = span(y => alpha(w >> 1, y), h);
  const cx = (left + right) / 2, cy = (top + bottom) / 2, rx = (right - left) / 2 - TRIM + 2, ry = (bottom - top) / 2 - TRIM + 2;

  // The outline, measured in every direction and made symmetric and smooth.
  const N = 720, ray = [];
  for (let i = 0; i < N; i++) {
    const c = Math.cos(i * 2 * Math.PI / N), s = Math.sin(i * 2 * Math.PI / N);
    let r = w * 0.75;
    while (between(alpha, cx + c * r, cy + s * r) < 128) r -= 0.1;
    ray.push(Math.hypot(c * (r - TRIM + 2) / rx, s * (r - TRIM + 2) / ry));
  }
  const angle = i => (i % N + N) % N;
  const even = ray.map((_, i) => (ray[i] + ray[angle(N / 2 - i)] + ray[angle(-i)] + ray[angle(N / 2 + i)]) / 4);
  const smooth = even.map((_, i) => { let sum = 0, all = 0; for (let k = -9; k <= 9; k++) { const g = Math.exp(-k * k / 32); sum += even[angle(i + k)] * g; all += g; } return sum / all; });
  const edge = a => { const t = (a / (2 * Math.PI) * N % N + N) % N, i = Math.floor(t); return smooth[i] + (smooth[angle(i + 1)] - smooth[i]) * (t - i); };

  // Colours: a light blur removes the noise of 8-bit colour, and stays inside the clean part.
  const at = (u, v) => {
    const r = Math.hypot(u, v), limit = edge(Math.atan2(v, u)) * (1 - 3 / rx);
    const k = r > limit ? limit / r : 1, x = cx + u * k * rx, y = cy + v * k * ry;
    return [0, 1, 2].map(c => between((x, y) => px[(y * w + x) * 4 + c], x, y));
  };
  const G = 512, grid = new Float32Array((G + 1) * (G + 1) * 3), pass = new Float32Array(grid.length), kernel = [1, 4, 6, 4, 1].map(x => x / 16);
  for (let y = 0; y <= G; y++) for (let x = 0; x <= G; x++) grid.set(at(x / G * 2 - 1, y / G * 2 - 1), (y * (G + 1) + x) * 3);
  const clamp = i => Math.max(0, Math.min(G, i));
  for (let round = 0; round < 2; round++) for (const [dx, dy] of [[1, 0], [0, 1]]) {
    for (let y = 0; y <= G; y++) for (let x = 0; x <= G; x++) for (let c = 0; c < 3; c++) {
      let sum = 0;
      for (let k = -2; k <= 2; k++) sum += grid[(clamp(y + dy * k) * (G + 1) + clamp(x + dx * k)) * 3 + c] * kernel[k + 2];
      pass[(y * (G + 1) + x) * 3 + c] = sum;
    }
    grid.set(pass);
  }
  const color = (u, v) => {
    const x = clamp((u + 1) / 2 * G), y = clamp((v + 1) / 2 * G), x0 = Math.min(G - 1, Math.floor(x)), y0 = Math.min(G - 1, Math.floor(y)), fx = x - x0, fy = y - y0, i = (y0 * (G + 1) + x0) * 3, j = i + (G + 1) * 3;
    return [0, 1, 2].map(c => (grid[i + c] * (1 - fx) + grid[i + 3 + c] * fx) * (1 - fy) + (grid[j + c] * (1 - fx) + grid[j + 3 + c] * fx) * fy);
  };
  return { edge, color };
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

/** The logo itself. `margin` is a share of the canvas on every side. */
export function icon(logo, size, margin = 0, samples = 4) {
  const half = size / 2, r = half * (1 - margin * 2);
  return draw(size, size, (x, y) => {
    const u = (x - half) / r, v = (y - half) / r;
    return Math.hypot(u, v) <= logo.edge(Math.atan2(v, u)) ? [...logo.color(u, v), 1] : [0, 0, 0, 0];
  }, samples);
}

/**
 * The gradient filling a rounded rectangle, for places where the bare square would look odd.
 * The glow follows the outline, the middle stretches, and the night on top reaches further
 * down than in the logo, so that the white name is easy to read on it.
 */
export function plate(logo, width, height, radius) {
  const half = height / 2, night = 1.5;
  const edgeOf = (dx, dy) => {
    // Distance from the centre of an end to the outline, in a direction.
    const c = Math.abs(dx), s = Math.abs(dy), flat = half - radius;
    let r = Math.min(c ? half / c : Infinity, s ? half / s : Infinity);
    if (c * r > flat && s * r > flat) {
      const b = flat * (c + s);
      r = b + Math.sqrt(Math.max(0, b * b - 2 * flat * flat + radius * radius));
    }
    return r;
  };
  return (x, y) => {
    const dx = x < half ? x - half : x > width - half ? x - (width - half) : 0, dy = y - half, r = Math.hypot(dx, dy);
    if (r > 0 && r > edgeOf(dx / r, dy / r) + 1e-6) return [0, 0, 0, 0];
    if (r < 1e-6) return [...logo.color(0, Math.pow(0.5, night) * 2 - 1), 1];
    const near = r / edgeOf(dx / r, dy / r), a = Math.atan2(dy, dx), out = near * logo.edge(a);
    const u = Math.cos(a) * out, v = Math.sin(a) * out, dark = Math.pow((v + 1) / 2, night) * 2 - 1;
    return [...logo.color(u, v + (dark - v) * (1 - near ** 4)), 1];
  };
}

/**
 * The plate with soft feathered edges on all four sides and light ±1 triangular dithering on both
 * colour and alpha. Reaches zero alpha strictly inside the canvas so scaled GPU draws never show a
 * hard edge, border or crease.
 */
export function softPlate(logo, width, height, { margin = 10, feather = 84, coreRadius = 52 } = {}) {
  const cx = width / 2, cy = height / 2;
  const rx = cx - margin - feather, ry = cy - margin - feather;
  const bx = Math.max(0, rx - coreRadius), by = Math.max(0, ry - coreRadius);
  // Map the gradient colour field smoothly across the core + inner feather using a C-infinity
  // soft clamp so the blue/blush/orange glow shines outward with zero rim shelf or crease.
  const colorHalf = ry + feather * 0.58, colorW = (rx + feather * 0.58) * 2;
  const colorR = Math.min(colorHalf, coreRadius + feather * 0.58);
  const colorLeft = cx - colorW / 2, colorTop = cy - colorHalf, night = 1.5;
  const edgeOf = (dx, dy) => {
    const c = Math.abs(dx), s = Math.abs(dy), flat = colorHalf - colorR;
    let r = Math.min(c ? colorHalf / c : Infinity, s ? colorHalf / s : Infinity);
    if (c * r > flat && s * r > flat) {
      const b = flat * (c + s);
      r = b + Math.sqrt(Math.max(0, b * b - 2 * flat * flat + colorR * colorR));
    }
    return r;
  };
  const colorAt = (x, y) => {
    const px = x - colorLeft, py = y - colorTop;
    const dx = px < colorHalf ? px - colorHalf : px > colorW - colorHalf ? px - (colorW - colorHalf) : 0;
    const dy = py - colorHalf, r = Math.hypot(dx, dy);
    if (r < 1e-6) return logo.color(0, Math.pow(0.5, night) * 2 - 1);
    const rawNear = r / edgeOf(dx / r, dy / r);
    const near = rawNear / Math.pow(1 + Math.pow(rawNear, 6), 1 / 6);
    const a = Math.atan2(dy, dx), out = near * logo.edge(a);
    const u = Math.cos(a) * out, v = Math.sin(a) * out, dark = Math.pow((v + 1) / 2, night) * 2 - 1;
    return logo.color(u, v + (dark - v) * (1 - near ** 4));
  };

  const px = Buffer.alloc(width * height * 4);
  let seed = 0x51195723;
  const dither = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    const a = seed / 4294967296;
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return a + seed / 4294967296 - 1;
  };
  const clampByte = v => Math.max(0, Math.min(255, Math.round(v)));

  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    const qx = Math.max(0, Math.abs(x + 0.5 - cx) - bx);
    const qy = Math.max(0, Math.abs(y + 0.5 - cy) - by);
    const d = Math.hypot(qx, qy) - coreRadius;
    if (d >= feather) continue;
    let alpha = 1;
    if (d > 0) {
      const t = d / feather;
      // Quintic smootherstep has zero 1st and 2nd derivatives at both ends (no Mach-band crease).
      const s = 1 - t * t * t * (t * (6 * t - 15) + 10);
      alpha = Math.pow(Math.max(0, s), 1.35);
    }
    const [r, g, b] = colorAt(x + 0.5, y + 0.5);
    const o = (y * width + x) * 4;
    const dc = dither();
    const aByte = alpha >= 1 ? 255 : clampByte(alpha * 255 + dither() * 0.75);
    if (aByte === 0) continue;
    px[o] = clampByte(r + dc);
    px[o + 1] = clampByte(g + dc);
    px[o + 2] = clampByte(b + dc);
    px[o + 3] = aByte;
  }
  return { width, height, px };
}

/** The outlines of an SVG file with one path of M, L, Q and Z. */
export function loadOutline(file) {
  const svg = fs.readFileSync(file, 'utf8'), [, , width, height] = svg.match(/viewBox="([^"]+)"/)[1].split(' ').map(Number);
  return { d: svg.match(/ d="([^"]+)"/)[1], width, height };
}

/** Draws outlines in white over an image, scaled and moved. */
export function overlay(image, outline, scale, left, top, samples = 8) {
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
  cover.forEach((c, i) => {
    if (c > 0) for (let k = 0; k < 4; k++) image.px[i * 4 + k] = Math.round(image.px[i * 4 + k] + (255 - image.px[i * 4 + k]) * Math.min(1, c));
  });
  return image;
}
