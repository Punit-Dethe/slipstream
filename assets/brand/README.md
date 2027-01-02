# Logo

The logo is the pixel star: 12 × 12 pixels, chosen by the owner on 2027-01-02, with soft sky blue on its
right. On a dark background it always lies on its paper: the faded squares turn muddy on black. It is used in three ways:

- **The icon**: the star on its warm paper, in a rounded square. App icons, taskbar, tray.
- **The banner**: the star to the left of the name, on paper. README and web pages.
- **The start screen of the phones**: only the star, on paper.

Where a system allows one colour only (Android status bar and themed icons), pixels turn into noise at that size, so the
star becomes one smooth shape with its eyes open.

The star lives as a grid of colours in `logo.mjs`. To draw everything again, from anywhere, without installing anything:

```bash
node assets/brand/generate-icons.mjs
```

| File | What it is |
| --- | --- |
| `logo.mjs`, `generate-icons.mjs` | The star, its colours, and everything below |
| `slipstream-star.svg` | The star alone, without paper |
| `perch-24.png` (from `page.mjs`) | The star with its happy face, two pixels a square: the notice of a new version |
| `slipstream-star-12.png` | One pixel a square, paper taken out: the desktop app draws its logo from it |
| `wordmark.svg` | The name in Instrument Sans SemiBold (SIL Open Font License 1.1), -3 % spacing, as outlines |
| `slipstream-icon-{1024,192,64}.png` | Linux packages, desktop app, Shelf, macOS menu bar |
| `slipstream-icon-macos-1024.png` | macOS app icon, with Apple's margin |
| `slipstream.ico` | Windows: 16, 20, 24, 32, 40, 48, 64 and 256 px |
| `slipstream-banner.png` | The banner |
| `slipstream-icon-contact-sheet.png` | All small sizes on dark, light and white, to check by eye |

It also writes the iPhone icon and start screen picture, and for Android the launcher icons, the status bar icon and the
start screen star. Record the pictures of the Android tests again afterwards:
`./gradlew :app:recordPaparazziDebug --tests '*ScreenshotTest.brand*'`.
