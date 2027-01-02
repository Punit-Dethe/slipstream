// The colours of the star as a wall of pixels, for the picture of the Shelf in Settings.
//   node assets/brand/pixels.mjs     (needs ffmpeg)
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
const W = 36, H = 17;
// How much white is in it: a quiet wall, the Shelf is what matters.
const SOFT = 0.52;
// Pink, red, orange and sky, where the star has them.
const spots = [[0.02, 0.1, 255, 105, 186], [0.3, 0.75, 254, 45, 76], [0.55, 0.15, 250, 71, 42], [0.78, 0.7, 251, 140, 50], [1.02, 0.2, 95, 180, 230]];
let seed = 7;
const chance = () => ((seed = (seed * 48271) % 2147483647) / 2147483647);
const pixels = Buffer.alloc(W * H * 3);
for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
    let sum = 0, color = [0, 0, 0];
    for (const [sx, sy, ...c] of spots) {
        const near = 1 / (((x / (W - 1) - sx) * 1.5) ** 2 + ((y / (H - 1) - sy) * 0.55) ** 2 + 0.012) ** 1.7;
        sum += near;
        c.forEach((v, i) => (color[i] += v * near));
    }
    const pale = SOFT + 0.16 * chance() ** 2;
    color.forEach((v, i) => (pixels[(y * W + x) * 3 + i] = Math.round((v / sum) * (1 - pale) + 255 * pale)));
}
const out = fileURLToPath(new URL("../../crates/cloudwind-desktop/assets/pixels.png", import.meta.url));
execFileSync("ffmpeg", ["-v", "error", "-y", "-f", "rawvideo", "-pixel_format", "rgb24", "-video_size", `${W}x${H}`, "-i", "-", out], { input: pixels });
