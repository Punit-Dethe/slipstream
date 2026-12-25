# Slipstream for iOS

Slipstream runs on iOS 17 and later. Tap **Join Your Devices** and scan a code from one of your computers to sync over pinned HTTPS. Allow Local Network access when prompted. Or tap **Sign in with Google** to restore and sync collections from Google Drive without a computer nearby. The share extension queues items for Slipstream to send when the app opens. Locked collections and protected items open with Face ID, Touch ID or the passcode of the iPhone ([rules](../docs/LOCKED_COLLECTIONS.md)).

## Build and test

From the repository root on a Mac with Xcode, an iOS simulator and XcodeGen installed:

~~~sh
xcodegen generate --spec ios/project.yml
open ios/Slipstream.xcodeproj
xcodebuild -project ios/Slipstream.xcodeproj -scheme Slipstream \
  -destination 'platform=iOS Simulator,name=iPhone 16' \
  CODE_SIGNING_ALLOWED=NO test
~~~

Use an installed simulator name. The local suite skips the live-agent test unless the fixture points to a running Rust test agent. The iOS GitHub Actions workflow provisions a Shelf-enabled agent in a temporary directory and uses synthetic payloads to exercise QR offer enrollment, pinned TLS, Quick Send, outbox batch download and acknowledgement. The framing tests read the same Rust-produced fixture as Android.

The workflow uploads **slipstream-ios-simulator**, **slipstream-ios-screenshots**, **slipstream-ios-unsigned-ipas** and **slipstream-ios-test-results**. The simulator ZIP contains a runnable simulator app. Extract it and run the following from the directory containing the app with a simulator booted:

~~~sh
xcrun simctl install booted Slipstream.app
xcrun simctl launch booted app.slipstream.ios
~~~

## Sideload from Windows

1. Download the **slipstream-ios-unsigned-ipas** artifact from a successful iOS workflow and extract the artifact ZIP. **Slipstream-unsigned.ipa** contains the app and share extension. **Slipstream-standalone-unsigned.ipa** contains the app for signing setups that do not support its App Group.
2. Uninstall the Microsoft Store editions of iTunes and iCloud if installed. Use the **Web iTunes** and **Web iCloud** links in Sideloadly's Windows download prompt to get the standalone installers from Apple. Install those packages and Sideloadly. Restart Windows if the installer requests it. [Sideloadly Windows setup](https://sideloadly.io/)
3. Unlock the iPhone, connect it to Windows by USB and tap **Trust** at the **Trust This Computer?** prompt. Open Sideloadly, select the iPhone, drag in the chosen IPA and enter your Apple Account in Sideloadly. Use **Apple ID sideload**, click **Start**, and follow the sign-in and two-factor prompts there.
4. On the iPhone, open **Settings → Privacy & Security → Developer Mode** and turn it on. Restart when prompted, then unlock and confirm **Turn On**. The setting may appear only after an installation attempt. [Apple Developer Mode instructions](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device)
5. Open **Settings → General → VPN & Device Management**, select the developer profile for the Apple Account used to sign, and confirm trust or verification if prompted. Open Slipstream and pair it with the PC. [Apple developer profile trust instructions](https://support.apple.com/en-us/118254)
6. A free Apple Account's provisioning profile expires after **7 days**. Enable Sideloadly's automatic refresh, or reconnect the iPhone and install over the existing copy using the same Apple Account and bundle ID before expiry. Keep the existing app installed while refreshing to retain its data. [Apple Personal Team limits](https://developer.apple.com/help/account/basics/about-your-developer-account/) · [Sideloadly refresh and expiry](https://sideloadly.io/faq.html)

### Share extension and Personal Team signing

The full app and extension need the same provisioned App Group, **group.app.slipstream**. It supplies the shared category mirror and outgoing queue, and the group name is also their shared Keychain access group. The unsigned IPA contains no signed entitlements or provisioning profiles. The accompanying **Slipstream-AppGroup.entitlements** describes the entitlement the signer must apply to both bundles. Changing the group during provisioning also requires rebuilding with a matching **SLIPSTREAM_APP_GROUP**. [Apple App Groups](https://developer.apple.com/documentation/xcode/configuring-app-groups) · [Apple shared Keychain access](https://developer.apple.com/documentation/security/sharing-access-to-keychain-items-among-a-collection-of-apps/)

If the Personal Team or Windows signing tool rejects or strips the App Group, install **Slipstream-standalone-unsigned.ipa**. The standalone app uses its own Keychain and storage. Pair through its camera and use the in-app send menu to pick Files or Photos, or type a note or link. It can receive from the PC and sync the shelf. The standalone package omits the share extension.

For development on a Mac, select your signing team for both targets in Xcode. To use the share extension, provision the App Group on that team and select it for both targets. If the group identifier is unavailable, set **SLIPSTREAM_APP_GROUP** to your provisioned group in project.yml and regenerate the project. Set **SLIPSTREAM_BUNDLE_ID** if your team also needs a different app identifier.

## Real-device checks

Verify camera scanning, Local Network permission and Wi-Fi rediscovery, share-sheet activation from Safari, Photos and Files with a provisioned App Group, large-file resume across foreground sessions, and saving to Photos or Files. The unsigned IPA requires device signing before any of these checks.
