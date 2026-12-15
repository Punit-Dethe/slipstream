# Connection Troubleshooting

## If your phone can't connect on Windows

1. Confirm your PC and phone are on the same local Wi-Fi network (not a guest network with client isolation).
2. Set the Windows network profile for your Wi-Fi or Ethernet connection to **Private** (Windows Settings → Network & internet → Properties → Network profile type → **Private network**).
3. If transfers or pairing are still blocked, re-run Slipstream Setup with its firewall option enabled, or add a Windows Defender Firewall **Inbound Rule**:
   - **Program:** `%LOCALAPPDATA%\Programs\Cloudwind\cloudwind-app.exe` (or your `cloudwind-app.exe` path)
   - **Protocol & Port:** TCP, local port `47615`
   - **Remote IP:** Local subnet
   - **Action:** Allow the connection
   - **Profile:** Private only
