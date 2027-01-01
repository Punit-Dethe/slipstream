import SwiftUI
import UIKit

/// How the app looks. Light unless the person chooses otherwise.
enum Appearance: String, CaseIterable, Identifiable {
    case light, dark, automatic

    var id: String { rawValue }

    var title: String {
        switch self {
        case .light: "Light"
        case .dark: "Dark"
        case .automatic: "Automatic"
        }
    }

    /// `nil` follows the iPhone.
    var scheme: ColorScheme? {
        switch self {
        case .light: .light
        case .dark: .dark
        case .automatic: nil
        }
    }
}

/// White page, quiet cards, neutral ink. The content brings the colour.
enum Theme {
    static let page = dynamic(0xFFFFFF, 0x000000)
    /// A card, a tile or a row on the page.
    static let card = dynamic(0xF3F3F5, 0x1A1A1C)
    /// Something that lies on a card.
    static let raised = dynamic(0xFFFFFF, 0x2A2A2D)
    /// A quiet button or a pressed row.
    static let fill = dynamic(0xE9E9EC, 0x2A2A2D)
    static let ink = dynamic(0x111113, 0xFFFFFF)
    /// Captions. Readable on the page and on a card.
    static let ink2 = dynamic(0x66666D, 0x9D9DA6)
    static let ink3 = dynamic(0xA3A3AA, 0x68686F)
    /// Text on ink.
    static let onInk = dynamic(0xFFFFFF, 0x111113)
    static let online = dynamic(0x1F9D4C, 0x30D158)
    /// The dot of the connection while it is being made.
    static let connecting = dynamic(0x007AFF, 0x0A84FF)
    static let warning = dynamic(0xB25A00, 0xFF9F0A)
    static let star = dynamic(0xD98A00, 0xFFB31A)

    static let cardRadius: CGFloat = 18
    /// Where the system starts a large title, so that the page below it starts there too: 20 on the wide iPhones and on
    /// iPad, 16 on the others.
    @MainActor static let pageMargin: CGFloat = min(UIScreen.main.bounds.width, UIScreen.main.bounds.height) >= 414 ? 20 : 16

    static func dynamic(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(hex: dark) : UIColor(hex: light) })
    }

    /// The one line of the logo's colours, used sparingly.
    static let brand = LinearGradient(colors: [Color(uiColor: UIColor(hex: 0x2F6BFF)), Color(uiColor: UIColor(hex: 0xFF7A2F))],
                                      startPoint: .topLeading, endPoint: .bottomTrailing)
}

extension UIColor {
    convenience init(hex: UInt32) {
        self.init(red: CGFloat((hex >> 16) & 255) / 255, green: CGFloat((hex >> 8) & 255) / 255,
                  blue: CGFloat(hex & 255) / 255, alpha: 1)
    }
}

/// The one important action of a screen.
struct InkButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.headline)
            .foregroundStyle(Theme.onInk)
            .padding(.horizontal, 20)
            .frame(minHeight: 50)
            .background(Theme.ink, in: .rect(cornerRadius: 15, style: .continuous))
            .opacity(configuration.isPressed ? 0.75 : isEnabled ? 1 : 0.4)
            .contentShape(.rect(cornerRadius: 15, style: .continuous))
    }
}

/// Everything beside it.
struct QuietButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(Theme.ink)
            .padding(.horizontal, 12)
            .frame(minHeight: 46)
            .background(Theme.fill, in: .rect(cornerRadius: 14, style: .continuous))
            .opacity(configuration.isPressed ? 0.6 : isEnabled ? 1 : 0.4)
            .contentShape(.rect(cornerRadius: 14, style: .continuous))
    }
}

/// Cards give way a little under the finger.
struct CardButtonStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? 0.97 : 1)
            .opacity(configuration.isPressed && reduceMotion ? 0.7 : 1)
            .animation(reduceMotion ? nil : .spring(response: 0.26, dampingFraction: 0.75), value: configuration.isPressed)
    }
}

extension View {
    /// Settings-like lists on the same page and the same cards as everything else.
    func themedList() -> some View {
        scrollContentBackground(.hidden).background(Theme.page.ignoresSafeArea())
    }
}
