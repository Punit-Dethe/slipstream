# Windows Firewall and SmartScreen

## LAN transfers and discovery

Slipstream listens on TCP 47615 by default. In release 0.1.2, the per-user Windows installer created no inbound firewall rule. The separate `cloudwind install` command tried to add a Private, local-subnet rule for its own installation under `Programs\Cloudwind`. Ordinary users could install the app, but Windows could deny the firewall change. The graphical installer normally installs under `Programs\Slipstream`.

- Windows Defender Firewall can ask to allow access when Slipstream first listens. If the network is trusted, select **Private networks** only. The timing and availability of this prompt depend on Windows policy and previous choices.
- If devices cannot connect, check that they are on the same trusted network and Windows shows the connection as **Private**. Run the installer with **Allow Slipstream transfers and discovery on Private networks** selected and approve the Windows administrator prompt. The installer allows inbound TCP 47615 for transfers and UDP 5353 for mDNS discovery. Both rules apply to the installed `cloudwind-app.exe` on the Private profile from the local subnet.
- For a portable copy or a custom LAN port, open **Windows Defender Firewall with Advanced Security → Inbound Rules → New Rule → Custom** as an administrator. Use the executable path and TCP local port shown in **Slipstream Settings → General**, restrict the remote address to **Local subnet**, choose **Allow the connection**, and select **Private** only. If Windows previously recorded an explicit block rule for that executable, an administrator may need to remove that block before the allow rule takes effect.

For a portable copy, create a second inbound rule for UDP 5353 with the same executable, Private profile and local subnet. A custom TCP port still uses UDP 5353 for discovery.

Setup and uninstall remain per-user. Setup requests elevation for the firewall operation when you select the option. Interactive Setup also offers to update an existing managed rule when upgrading from the TCP-only rule or changing the installation path. Interactive uninstall requests elevation to remove the managed rules. If approval is declined or uninstall runs silently, an administrator can remove the exact **Slipstream LAN (path)** and **Slipstream mDNS (path)** inbound rules later. User-created rules and rules for independent portable or CLI installs are managed separately.

## Download and launch warnings

The published 0.1.2 Windows installer is unsigned. Microsoft Defender SmartScreen may show **Windows protected your PC** with an unknown publisher before the installer opens. On machines that permit it, **More info → Run anyway** appears. Users should verify that the installer came from the official Slipstream GitHub release and matches the published SHA-256 before choosing to run it. Managed Windows policies may block execution. This warning is separate from Windows Defender Firewall asking to allow network access after launch. [Microsoft SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)

Two options for future releases:

- **Microsoft Azure Artifact Signing**, formerly Trusted Signing. Basic is advertised at USD $9.99/month for up to 5,000 signatures. Public Trust requires an eligible signing identity, Azure subscription, identity validation, and a Public Trust certificate profile. Microsoft currently limits individual Public Trust validation to the United States and Canada, and has a separate list of supported organization jurisdictions. [Microsoft pricing](https://azure.microsoft.com/en-ca/products/artifact-signing/) · [Public Trust prerequisites](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart)
- **Organization Validation code signing certificate.** Obtain a quote from a public certificate authority. Budget for the certificate, renewal, and a compliant hardware token, HSM, or hosted key service. The issuer verifies the organization and its request authority. [Sectigo code signing certificate policy](https://www.sectigo.com/uploads/legal/Code-Signing-CP-CPS-1.0.4.pdf)

A release signing workflow would timestamp and verify the Windows executables before packaging, then sign and verify the final installer. Windows can still show a reputation warning for a signed build, including one signed with EV. A valid signature lets Windows show the verified publisher. [Microsoft SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)
