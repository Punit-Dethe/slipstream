import SwiftUI
import UIKit

/// Shared brand accent tokens matching Android's DarkCwColors.
enum BrandColor {
    static let blue = Color(red: 0x0A / 255.0, green: 0x84 / 255.0, blue: 0xFF / 255.0)
    static let amber = Color(red: 0xFF / 255.0, green: 0x9F / 255.0, blue: 0x0A / 255.0)
    static let green = Color(red: 0x30 / 255.0, green: 0xD1 / 255.0, blue: 0x58 / 255.0)
    static let red = Color(red: 0xFF / 255.0, green: 0x45 / 255.0, blue: 0x3A / 255.0)
}

private func hueToRGB(_ p: Double, _ q: Double, _ tIn: Double) -> Double {
    var t = tIn
    if t < 0 { t += 1 }
    if t > 1 { t -= 1 }
    if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t }
    if t < 0.5 { return q }
    if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0 }
    return p
}

/// Lifts dark collection colors in HSL so folder icons and swatches remain calm and clearly
/// visible on dark cards while keeping the same hue. Already-bright colors stay unchanged.
func liftCollectionRGB(_ r: Double, _ g: Double, _ b: Double) -> (Double, Double, Double) {
    let maxC = max(r, max(g, b))
    let minC = min(r, min(g, b))
    let d = maxC - minC
    let l = (maxC + minC) / 2.0
    if l >= 0.45 { return (r, g, b) }

    var h = 0.0
    var s = 0.0
    if d > 0 {
        s = l > 0.5 ? d / (2.0 - maxC - minC) : d / (maxC + minC)
        if maxC == r {
            h = ((g - b) / d + (g < b ? 6.0 : 0.0)) / 6.0
        } else if maxC == g {
            h = ((b - r) / d + 2.0) / 6.0
        } else {
            h = ((r - g) / d + 4.0) / 6.0
        }
    }

    let newL = 0.62 + (l / 0.45) * 0.06
    let newS = s > 0.05 ? min(0.60, max(0.35, s * 1.25)) : s
    if newS == 0 { return (newL, newL, newL) }

    let q = newL < 0.5 ? newL * (1.0 + newS) : newL + newS - newL * newS
    let p = 2.0 * newL - q
    return (
        hueToRGB(p, q, h + 1.0 / 3.0),
        hueToRGB(p, q, h),
        hueToRGB(p, q, h - 1.0 / 3.0)
    )
}

func parseCollectionHexRGB(_ value: String?) -> (Double, Double, Double)? {
    guard let raw = value?.trimmingCharacters(in: .whitespacesAndNewlines),
          raw.hasPrefix("#") else { return nil }
    let hex = raw.dropFirst()
    guard hex.count == 6 || hex.count == 8,
          hex.allSatisfy(\.isHexDigit),
          let rgb = UInt32(hex.prefix(6), radix: 16) else { return nil }
    return (
        Double((rgb >> 16) & 0xFF) / 255.0,
        Double((rgb >> 8) & 0xFF) / 255.0,
        Double(rgb & 0xFF) / 255.0
    )
}

/// Parses a stored collection hex color and lifts dark values for folder icons and swatches.
func collectionDisplayColor(_ value: String?) -> Color? {
    guard let (r, g, b) = parseCollectionHexRGB(value) else { return nil }
    let (nr, ng, nb) = liftCollectionRGB(r, g, b)
    return Color(red: nr, green: ng, blue: nb)
}

func collectionSwatchUIColor(_ value: String?) -> UIColor? {
    guard let (r, g, b) = parseCollectionHexRGB(value) else { return nil }
    let (nr, ng, nb) = liftCollectionRGB(r, g, b)
    return UIColor(red: nr, green: ng, blue: nb, alpha: 1.0)
}
