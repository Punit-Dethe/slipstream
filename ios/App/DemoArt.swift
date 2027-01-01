#if DEBUG
import UIKit

/// Drawn pictures for the sample library of the screenshots. Nothing in them comes from anywhere else.
enum DemoArt {
    private static func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor { UIColor(hex: hex).withAlphaComponent(alpha).cgColor }

    private static func render(_ size: CGSize, _ draw: (CGContext, CGSize) -> Void) -> Data {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: size, format: format).jpegData(withCompressionQuality: 0.9) { draw($0.cgContext, size) }
    }

    private static func gradient(_ context: CGContext, _ colors: [CGColor], from: CGFloat, to: CGFloat) {
        guard let gradient = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors as CFArray, locations: nil) else { return }
        context.drawLinearGradient(gradient, start: CGPoint(x: 0, y: from), end: CGPoint(x: 0, y: to),
                                   options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
    }

    /// Ridges one behind the other, each a little nearer and deeper, with haze between them.
    static func hills(sky: [UInt32], sun: (x: CGFloat, y: CGFloat, r: CGFloat, color: UInt32)?, ridges: [UInt32],
                      start: CGFloat, seed: Double, sharp: Double = 0.1, size: CGSize = CGSize(width: 900, height: 1080)) -> Data {
        render(size) { context, size in
            gradient(context, sky.map { color($0) }, from: 0, to: size.height * (start + 0.18))
            if let sun {
                let radius = sun.r * size.width
                context.setFillColor(color(sun.color, 0.22))
                context.fillEllipse(in: CGRect(x: sun.x * size.width - radius * 1.45, y: sun.y * size.height - radius * 1.45,
                                               width: radius * 2.9, height: radius * 2.9))
                context.setFillColor(color(sun.color, 0.95))
                context.fillEllipse(in: CGRect(x: sun.x * size.width - radius, y: sun.y * size.height - radius,
                                               width: radius * 2, height: radius * 2))
            }
            for (index, ridge) in ridges.enumerated() {
                let step = Double(index), first = Double(start)
                let base = first + (1 - first) * step / Double(ridges.count)
                let path = CGMutablePath()
                path.move(to: CGPoint(x: 0, y: size.height))
                var top = size.height
                for x in stride(from: 0.0, through: 1.0, by: 0.004) {
                    let long: Double = sin(x * 3.1 + seed + step * 1.9) * 0.5
                    let short: Double = sin(x * 7.3 + seed * 2 + step * 2.9) * 0.26
                    let edge: Double = abs(sin(x * 13 + step * 4.1 + seed)) * sharp
                    let grain: Double = sin(x * 41 + step) * sharp * 0.18
                    let y = CGFloat(base + (long + short + edge + grain) * 0.075) * size.height
                    top = min(top, y)
                    path.addLine(to: CGPoint(x: x * size.width, y: y))
                }
                path.addLine(to: CGPoint(x: size.width, y: size.height))
                path.closeSubpath()
                context.saveGState()
                context.addPath(path)
                context.clip()
                let haze = index + 1 < ridges.count ? color(sky[sky.count - 1], 0.55) : color(ridge)
                gradient(context, [color(ridge), color(ridge)], from: 0, to: size.height)
                gradient(context, [color(ridge, 0), haze], from: top, to: top + size.height * 0.34)
                context.restoreGState()
            }
        }
    }

    /// A poster of plain shapes.
    static func poster(paper: UInt32, _ a: UInt32, _ b: UInt32, _ c: UInt32, size: CGSize = CGSize(width: 1200, height: 800)) -> Data {
        render(size) { context, size in
            context.setFillColor(color(paper))
            context.fill(CGRect(origin: .zero, size: size))
            let unit = size.height / 4
            func quarter(_ column: CGFloat, _ row: CGFloat, _ span: CGFloat, _ start: CGFloat, _ fill: UInt32) {
                let corner = CGPoint(x: column * unit, y: row * unit)
                context.setFillColor(color(fill))
                context.move(to: corner)
                context.addArc(center: corner, radius: span * unit, startAngle: start, endAngle: start + .pi / 2, clockwise: false)
                context.closePath()
                context.fillPath()
            }
            quarter(0, 0, 2, 0, a)
            quarter(4, 0, 2, .pi / 2, c)
            quarter(2, 4, 2, -.pi / 2, b)
            quarter(6, 4, 2, .pi, a)
            context.setFillColor(color(c))
            context.fillEllipse(in: CGRect(x: 0.25 * unit, y: 2.25 * unit, width: 1.5 * unit, height: 1.5 * unit))
            context.setFillColor(color(b))
            context.fillEllipse(in: CGRect(x: 4.5 * unit, y: 0.5 * unit, width: unit, height: unit))
        }
    }

    static var dunes: Data {
        hills(sky: [0xF9E3C8, 0xF4BE94, 0xEB9A6E], sun: (0.68, 0.27, 0.085, 0xFFF6E3),
              ridges: [0xDD9468, 0xC67350, 0x99503A, 0x64302B], start: 0.44, seed: 0.6, sharp: 0.02)
    }
    static var pines: Data {
        hills(sky: [0xF0F4F0, 0xD5E1DA], sun: nil, ridges: [0xB3C8BE, 0x85A497, 0x51766A, 0x27483F], start: 0.34, seed: 2.2, sharp: 0.42)
    }
    static var coast: Data {
        hills(sky: [0x2A4B73, 0x6E97B8, 0xF3C39A], sun: (0.3, 0.42, 0.06, 0xFFF1D8),
              ridges: [0x6F8CA3, 0x3F6480, 0x24465F, 0x122B3F], start: 0.5, seed: 4.1, sharp: 0.05)
    }
    static var snow: Data {
        hills(sky: [0xBBD4EE, 0xE6F0FA], sun: nil, ridges: [0xC7D9EC, 0x9FBBD9, 0xD9E6F3, 0xF4F8FC], start: 0.38, seed: 5.3, sharp: 0.55)
    }
    static var walk: Data { poster(paper: 0xF3EDE2, 0xE4572E, 0xF0B33A, 0x1F3F57) }
    static var tiles: Data { poster(paper: 0x17364F, 0xF3EDE2, 0xE4572E, 0x7FB2A8) }
}
#endif
