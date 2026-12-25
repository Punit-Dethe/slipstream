# Slipstream logo

The gradient is the logo. It has no shape inside, so it is used in two ways:

- **The icon**: the gradient in its rounded square. App icons, taskbar, tray, small places. No text on it.
- **The plate**: the gradient in a wide rounded rectangle with the name on it. Wherever the square alone would look odd: README, banners.
  The name sits on the dark upper part, in white.
- **The phone splash**: a still black screen with the crisp white name and the bottom-edge "Rising glow" strip with light ±1 noise dithering (`splash_glow.png` + `splash_wordmark.xml` on Android; `SplashGlow` + `SplashWordmark` in `ios/Assets.xcassets`).

Where a system allows one colour only (Android status bar and themed icons), the gradient becomes a fade from faint to solid in the same shape.

To change the logo, replace the source and run, from anywhere, without installing anything:

```bash
node assets/brand/generate-icons.mjs
```

| File | What it is |
| --- | --- |
| `slipstream-logo-source.png` | The gradient the owner chose on 2026-12-25: night, blue, a soft blush, orange. The script trims its outermost pixels. |
| `slipstream-wordmark.svg` | "Slipstream" in Instrument Sans SemiBold (SIL Open Font License 1.1), -3 % spacing, as outlines |
| `logo.mjs`, `generate-icons.mjs` | Draw everything below |
| `slipstream-icon-{1024,192,64}.png` | Linux packages, desktop app, Shelf, macOS menu bar |
| `slipstream-icon-macos-1024.png` | macOS app icon, with Apple's margin |
| `slipstream.ico` | Windows: 16, 20, 24, 32, 40, 48, 64 and 256 px |
| `slipstream-banner.png` | The plate |
| `slipstream-icon-contact-sheet.png` | All small sizes on dark, light and white, to check by eye |

It also writes the iPhone icon and splash assets, and for Android the launcher icons, the status bar icon and the splash glow and wordmark. Record the pictures of the Android
tests again afterwards: `./gradlew :app:recordPaparazziDebug --tests '*ScreenshotTest.brand*'`.
