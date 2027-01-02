import SwiftUI
import UIKit

/// Perch, the star of the logo, as on the computer (crates/cloudwind-desktop/src/pixels.rs). It lights up pixel by pixel,
/// hops for joy and then smiles.
struct Perch: View {
    var size: CGFloat
    /// Shows the end at once.
    var still = false
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var began = Date()

    var body: some View {
        Group {
            if still || reduceMotion {
                Canvas { Self.draw(in: $0, size: $1, now: nil) }
            } else {
                TimelineView(.animation) { time in
                    Canvas { Self.draw(in: $0, size: $1, now: time.date.timeIntervalSince(began)) }
                }
            }
        }
        // The jump needs some room above.
        .frame(width: side, height: side * 1.5)
        .padding(.top, -side * 0.25)
        .padding(.bottom, -side * 0.25)
        // The logo needs a white ground; on a dark page it has its tile.
        .padding(scheme == .dark ? size * 0.14 : 0)
        .background(scheme == .dark ? Color.white : .clear, in: .rect(cornerRadius: size * 0.3, style: .continuous))
        .accessibilityHidden(true)
    }

    private var side: CGFloat { scheme == .dark ? size * 0.9 : size }

    private typealias Part = (x: Double, y: Double, w: Double, h: Double, white: Bool)
    private static let open: [Part] = [(4, 4.5, 1, 1.5, false), (7, 4.5, 1, 1.5, false), (4.5, 4.5, 0.5, 0.5, true), (7.5, 4.5, 0.5, 0.5, true)]
    private static let shut: [Part] = [(3.75, 5.5, 1.5, 0.5, false), (6.75, 5.5, 1.5, 0.5, false)]
    private static let happy: [Part] = [
        (3.5, 5.5, 0.5, 0.5, false), (4, 5, 1, 0.5, false), (5, 5.5, 0.5, 0.5, false),
        (6.5, 5.5, 0.5, 0.5, false), (7, 5, 1, 0.5, false), (8, 5.5, 0.5, 0.5, false)
    ]
    private static let curve: [Part] = [(5, 6.5, 0.5, 0.5, false), (5.5, 7, 1, 0.5, false), (6.5, 6.5, 0.5, 0.5, false)]
    private static let laugh: [Part] = [(5, 6.5, 2, 0.5, false), (5.5, 7, 1, 0.5, false)]

    private struct Pixel {
        let x, y: Int
        let color: Color
        /// When it lights up, from 0 for the heart to 1.
        let turn: Double
    }

    private static let star: [Pixel] = {
        guard let url = Bundle.main.url(forResource: "slipstream-star-12", withExtension: "png"),
              let logo = UIImage(contentsOfFile: url.path)?.cgImage else { return [] }
        var bytes = [UInt8](repeating: 0, count: 12 * 12 * 4)
        // On white, which is the ground it always has.
        bytes.withUnsafeMutableBytes { raw in
            guard let context = CGContext(data: raw.baseAddress, width: 12, height: 12, bitsPerComponent: 8, bytesPerRow: 48,
                                          space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
            context.interpolationQuality = .none
            context.draw(logo, in: CGRect(x: 0, y: 0, width: 12, height: 12))
        }
        let order = (0..<144).filter { bytes[$0 * 4 + 3] > 0 }.sorted { far($0) < far($1) }
        return order.enumerated().map { rank, at in
            let (x, y) = (at % 12, at / 12)
            // The logo looks to one side. Here the face is drawn on top, so its eyes are filled in.
            let from = y != 5 ? x : [4: 3, 5: 3, 7: 6, 8: 6][x] ?? x
            let pixel = (y * 12 + from) * 4
            let part = { (i: Int) in Double(min(255, Int(bytes[pixel + i]) + 255 - Int(bytes[pixel + 3]))) / 255 }
            return Pixel(x: x, y: y, color: Color(.sRGB, red: part(0), green: part(1), blue: part(2)),
                         turn: pow(Double(rank) / Double(order.count - 1), 0.6))
        }
    }()

    private static func far(_ at: Int) -> Double {
        // The same small number for the same pixel every time.
        var n = UInt32(at) &* 0x9e37_79b1 ^ 6 &* 0x85eb_ca6b
        n = (n ^ n >> 15) &* 0x2c1b_3c6d
        n = (n ^ n >> 12) &* 0x297a_2d39
        return hypot(Double(at % 12) - 5, Double(at / 12) - 5.5) + 2.2 * Double((n ^ n >> 15) % 65_536) / 65_536
    }

    private static let fill = 1.35, pop = 0.24, blink = 0.13
    private static let awake = 0.1 + fill + pop

    private static func smooth(_ t: Double) -> Double { let t = min(max(t, 0), 1); return t * t * (3 - 2 * t) }
    /// Goes a little too far and comes back.
    private static func springy(_ t: Double) -> Double { let t = min(max(t, 0), 1) - 1; return 1 + 2.9 * t * t * t + 1.9 * t * t }

    /// Crouch, jump and land: how high it is (0 to 1), and how much taller than usual.
    private static func hop(_ t: Double) -> (up: Double, taller: Double) {
        let crouch = 0.13, flight = 0.34, landing = 0.22
        let p = (t - crouch) / flight
        if t < 0 || t >= crouch + flight + landing { return (0, 0) }
        if p < 0 { return (0, -0.16 * smooth(t / crouch)) }
        if p < 1 { return (4 * p * (1 - p), p < 0.25 ? -0.16 + 0.28 * smooth(p * 4) : 0.12 * (1 - smooth((p - 0.25) / 0.75))) }
        return (0, -0.17 * sin(.pi * pow((t - crouch - flight) / landing, 0.7)))
    }

    /// `now` is how long it has been there; nil is the end of it all.
    private static func draw(in context: GraphicsContext, size: CGSize, now: Double?) {
        var context = context
        let side = Double(size.width), pitch = side / 12
        let (up, taller) = now.map { hop($0 - awake) } ?? (0, 0)
        let float = now.map { 0.018 * sin(max(0, $0 - awake) * 1.75) } ?? 0
        context.translateBy(x: side / 2, y: (Double(size.height) - side) / 2 + side * 0.94 - (up * 0.14 + float) * side)
        context.scaleBy(x: 1 - 0.7 * taller, y: 1 + taller)
        context.translateBy(x: -side / 2, y: -side * 0.94)
        for pixel in star {
            let grown = now.map { springy(($0 - 0.1 - fill * pixel.turn) / pop) } ?? 1
            guard grown > 0 else { continue }
            // A hair wider than a pixel, or lines show between them.
            let w = pitch * grown * 1.02
            context.fill(Path(CGRect(x: (Double(pixel.x) + 0.5) * pitch - w / 2, y: (Double(pixel.y) + 0.5) * pitch - w / 2, width: w, height: w)),
                         with: .color(pixel.color))
        }
        if let now, now < awake { return }
        let joy = now.map { $0 < awake + 2.2 } ?? false
        let blinks = now.map { $0 - awake < blink || (!joy && $0.truncatingRemainder(dividingBy: 4.2) < blink) } ?? false
        for part in (blinks ? shut : joy ? happy : open) + (joy ? laugh : curve) {
            context.fill(Path(CGRect(x: part.x * pitch, y: part.y * pitch, width: part.w * pitch, height: part.h * pitch)),
                         with: .color(part.white ? .white : Color(uiColor: UIColor(hex: 0x16141A))))
        }
    }
}
