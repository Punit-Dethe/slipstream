import ImageIO
import QuickLookThumbnailing
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// A small picture for a card and the colour its lower edge melts into.
final class CardPicture: @unchecked Sendable {
    let image: UIImage
    /// Taken from the lower edge of the picture itself.
    let melt: UIColor
    /// Whether dark text is the readable one on `melt`.
    let darkInk: Bool

    init(_ image: CGImage) {
        self.image = UIImage(cgImage: image)
        let edge = Self.edge(of: image)
        melt = UIColor(red: edge.r, green: edge.g, blue: edge.b, alpha: 1)
        darkInk = Self.luminance(edge) > 0.19
    }

    /// The mean colour of the lowest eighth.
    private static func edge(of image: CGImage) -> (r: Double, g: Double, b: Double) {
        let height = max(1, image.height / 8), columns = 6
        guard let strip = image.cropping(to: CGRect(x: 0, y: image.height - height, width: image.width, height: height)),
              let context = CGContext(data: nil, width: columns, height: 1, bitsPerComponent: 8, bytesPerRow: columns * 4,
                                      space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let bytes = context.data?.assumingMemoryBound(to: UInt8.self) else { return (0.95, 0.95, 0.96) }
        // Pictures with a see-through background lie on white.
        context.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: columns, height: 1))
        context.interpolationQuality = .medium
        context.draw(strip, in: CGRect(x: 0, y: 0, width: columns, height: 1))
        var sum = (0.0, 0.0, 0.0)
        for column in 0..<columns {
            sum.0 += Double(bytes[column * 4])
            sum.1 += Double(bytes[column * 4 + 1])
            sum.2 += Double(bytes[column * 4 + 2])
        }
        let scale = 255.0 * Double(columns)
        return (sum.0 / scale, sum.1 / scale, sum.2 / scale)
    }

    static func luminance(_ c: (r: Double, g: Double, b: Double)) -> Double {
        func linear(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }
}

/// Makes small pictures off the main thread and keeps the last ones. Nothing is decoded at its full size.
@MainActor
enum Pictures {
    private static let cache: NSCache<NSString, CardPicture> = {
        let cache = NSCache<NSString, CardPicture>()
        cache.totalCostLimit = 24 << 20
        return cache
    }()

    static func kept(_ key: String) -> CardPicture? { cache.object(forKey: key as NSString) }

    static func make(_ key: String?, from data: Data, pixels: Int) async -> CardPicture? {
        await keep(key) { CGImageSourceCreateWithData(data as CFData, nil).flatMap { small($0, pixels) } }
    }

    static func make(_ key: String?, from file: URL, pixels: Int) async -> CardPicture? {
        await keep(key) { CGImageSourceCreateWithURL(file as CFURL, nil).flatMap { small($0, pixels) } }
    }

    /// The system's own thumbnail: a frame of a video, the first page of a document.
    static func preview(_ key: String?, of file: URL, mime: String?, pixels: Int) async -> CardPicture? {
        if let key, let kept = kept(key) { return kept }
        let side = CGFloat(pixels)
        let request = QLThumbnailGenerator.Request(fileAt: file, size: CGSize(width: side, height: side), scale: 1,
                                                   representationTypes: .thumbnail)
        // Stored files are named by their digest.
        request.contentType = mime.flatMap { UTType(mimeType: $0) }
        guard let made = try? await QLThumbnailGenerator.shared.generateBestRepresentation(for: request) else { return nil }
        let image = made.cgImage
        return await keep(key) { image }
    }

    private static func keep(_ key: String?, _ make: @escaping @Sendable () -> CGImage?) async -> CardPicture? {
        if let key, let kept = kept(key) { return kept }
        let picture = await Task.detached(priority: .userInitiated) { make().map(CardPicture.init) }.value
        if let picture, let key, let image = picture.image.cgImage {
            cache.setObject(picture, forKey: key as NSString, cost: image.bytesPerRow * image.height)
        }
        return picture
    }

    nonisolated private static func small(_ source: CGImageSource, _ pixels: Int) -> CGImage? {
        CGImageSourceCreateThumbnailAtIndex(source, 0, [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: pixels
        ] as CFDictionary)
    }
}

extension ShelfModel {
    /// The picture of an item for a card. What was locked is never kept.
    func picture(of clip: Clip, pixels: Int) async -> CardPicture? {
        guard !clip.isProtected || clip.isOpened else { return nil }
        let key = clip.isOpened ? nil : "\(clip.id)-\(clip.updated)-\(pixels)"
        if let key, let kept = Pictures.kept(key) { return kept }
        if let data = clip.picture, let picture = await Pictures.make(key, from: data, pixels: pixels) { return picture }
        if hasThumbnail(clip), let file = try? await clipFile(clip, thumbnail: true),
           let picture = await Pictures.make(key, from: file, pixels: pixels) { return picture }
        guard !Task.isCancelled, !clip.isOpened, let file = clip.blobHash.flatMap({ library?.localFile($0) }) else { return nil }
        if clip.mime?.hasPrefix("video/") == true { return await Pictures.preview(key, of: file, mime: clip.mime, pixels: pixels) }
        guard clip.kind == "image" || clip.mime?.hasPrefix("image/") == true else { return nil }
        return await Pictures.make(key, from: file, pixels: pixels)
    }

    func picture(of entry: Received, pixels: Int) async -> CardPicture? {
        guard entry.item.kind == "file", let file = receivedFile(entry) else { return nil }
        let key = "received-\(entry.id)-\(pixels)"
        if let kept = Pictures.kept(key) { return kept }
        if entry.item.mime?.hasPrefix("image/") == true { return await Pictures.make(key, from: file, pixels: pixels) }
        guard entry.item.mime?.hasPrefix("video/") == true else { return nil }
        return await Pictures.preview(key, of: file, mime: entry.item.mime, pixels: pixels)
    }
}
