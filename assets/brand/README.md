# Temporary Slipstream logo

Run `powershell -NoProfile -File assets/brand/generate-icons.ps1` from the repository root to regenerate the assets from `slipstream-logo-source.png`. Update the measured crop, corner radius, and mark bounds in the script when replacing the screenshot.

- `slipstream-icon-1024.png` is the master. The 514 × 470 px badge crop is centered without stretching in a 514 × 514 px transparent canvas and upscaled about 2× with bicubic interpolation.
- `slipstream-foreground-432.png` is the transparent black mark for Android adaptive icons. Pair it with a light background layer.
- `slipstream.ico` provides native Windows frames at 16, 20, 24, 32, 40, 48, 64, and 256 px. The tray loads the frame that matches the taskbar's small-icon metrics at launch.
- `slipstream-icon-64.png` is embedded by the desktop and shelf UI.
- `slipstream-icon-192.png` is the larger logo on the desktop About page, scaled down from the 1024 px master.
- `slipstream-icon-contact-sheet.png` shows the ICO frames and the expected tray artwork at 100%, 125%, 150%, and 200% scale.
