import SwiftUI
import UIKit

/// One item as a card, the same everywhere: large in Recent, small in a grid or a row. It shows only what the item is,
/// and the name of a link or a file. Where it came from and when is on its page.
struct ClipCard: View {
    enum Size { case tile, feature }

    var clip: Clip
    var size: Size = .tile
    /// The file is only in Google Drive.
    var remote = false
    /// Changes when it is worth trying to load the picture again.
    var pictureID = ""
    var load: () async -> CardPicture? = { nil }

    @State private var picture: CardPicture?
    @Environment(\.colorScheme) private var colorScheme
    @ScaledMetric(relativeTo: .caption) private var codeSize: CGFloat = 11.5
    @ScaledMetric(relativeTo: .footnote) private var largeCodeSize: CGFloat = 13.5

    private var large: Bool { size == .feature }
    private var isDark: Bool { colorScheme == .dark }
    private var radius: CGFloat { large ? 24 : Theme.cardRadius }
    private var inset: CGFloat { large ? 18 : 13 }
    private var titleFont: Font { large ? .headline : .subheadline.weight(.semibold) }

    private var glyph: CGFloat { large ? 54 : 38 }

    private var isSealed: Bool { clip.isProtected && !clip.isOpened }
    private var isVideo: Bool { clip.mime?.hasPrefix("video/") == true }
    private var isMedia: Bool { clip.kind == "image" || clip.mime?.hasPrefix("image/") == true || isVideo }
    private var colorValue: String { (clip.color ?? clip.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
    private var isColor: Bool { clip.kind == "color" && swatch(colorValue) != nil }
    private var isFavicon: Bool {
        picture.map { isLinkFavicon(imageKind: clip.image_kind, image: $0.image) } ?? false
    }

    private var customTitle: String? { clean(clip.custom_title) }
    /// Something fills the whole card.
    private var isCovered: Bool { !isSealed && (isColor || (picture != nil && !isFavicon)) }

    var body: some View {
        content
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.card)
            .clipShape(.rect(cornerRadius: radius, style: .continuous))
            .overlay(alignment: .topTrailing) { marks }
            .overlay {
                // A white picture or a white colour still ends somewhere on a white page.
                if isCovered {
                    RoundedRectangle(cornerRadius: radius, style: .continuous)
                        .strokeBorder(Theme.ink.opacity(0.07), lineWidth: 0.5)
                }
            }
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .contentShape(.rect(cornerRadius: radius, style: .continuous))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(spoken)
            .task(id: "\(clip.updated)-\(isSealed)-\(pictureID)") {
                guard !isSealed else { picture = nil; return }
                if let loaded = await load(), !Task.isCancelled { picture = loaded }
            }
    }

    @ViewBuilder
    private var content: some View {
        if isSealed {
            iconCard(title: clip.label) { MetallicFileGlyph(symbol: "lock", size: glyph) }
        } else if isColor {
            colorCard
        } else if isMedia {
            if let picture { pictureCard(picture) } else { fileCard }
        } else if clip.kind == "link" {
            linkCard
        } else if clip.kind == "file" {
            fileCard
        } else if isCodeClip(clip) {
            codeCard
        } else if isRichTextClip(clip) {
            richCard
        } else {
            textCard
        }
    }

    /// Star and cloud in the corner. On a picture they need something dark behind them.
    private var marks: some View {
        HStack(spacing: isCovered ? 6 : 2) {
            if remote { mark("icloud.fill") }
            if clip.favorite { mark("star.fill") }
        }
        .padding(large ? 14 : 9)
    }

    private func mark(_ symbol: String) -> some View {
        Image(systemName: symbol)
            .font(.system(size: large ? 14 : 11, weight: .semibold))
            .foregroundStyle(isCovered ? Color.white : Theme.ink)
            .frame(width: large ? 32 : 24, height: large ? 32 : 24)
            .background { if isCovered { Circle().fill(Color.black.opacity(0.62)) } }
    }

    // MARK: - Kinds

    private func pictureCard(_ picture: CardPicture) -> some View {
        titled(customTitle, lines: 1) {
            fill(picture).overlay {
                if isVideo {
                    Image(systemName: "play.fill")
                        .font(.system(size: large ? 21 : 14, weight: .semibold))
                        .foregroundStyle(.white)
                        .offset(x: large ? 2 : 1)
                        .frame(width: large ? 52 : 38, height: large ? 52 : 38)
                        .background(Color.black.opacity(0.62), in: Circle())
                }
            }
        }
    }

    @ViewBuilder
    private var linkCard: some View {
        // A link without a title shows its whole address, so its site is not said twice.
        let named = customTitle ?? clean(clip.title)
        let title = named ?? address
        let site = named == nil ? nil : self.site
        if let picture, !isFavicon {
            titled(title, lines: large ? 2 : 1, site: site) { fill(picture) }
        } else {
            iconCard(title: title, site: site) {
                if let picture, isFavicon {
                    Image(uiImage: picture.image).resizable().scaledToFit()
                        .frame(width: glyph, height: glyph)
                        .clipShape(.rect(cornerRadius: large ? 13 : 9, style: .continuous))
                } else {
                    MetallicFileGlyph(symbol: "globe", size: glyph)
                }
            }
        }
    }

    private var site: String? {
        guard let host = clip.link?.host, !host.isEmpty else { return nil }
        return host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
    }

    /// The address as people read it, without its scheme.
    private var address: String {
        guard let site, let path = clip.link?.path else { return clip.label }
        return path.count > 1 ? site + path : site
    }

    private var fileCard: some View {
        let name = clean(clip.name) ?? clip.label
        return iconCard(title: customTitle ?? name, truncation: .middle) {
            if isMedia {
                MetallicFileGlyph(symbol: isVideo ? "play.rectangle" : "photo", size: glyph)
            } else {
                MetallicFileGlyph(name: name, mime: clip.mime, size: glyph)
            }
        }
    }

    private var colorCard: some View {
        let ink: Color = useDarkTextOnCardColor(colorValue, isDarkBackground: isDark) ? .black.opacity(0.92) : .white
        return VStack(alignment: .leading, spacing: 2) {
            Spacer(minLength: 0)
            if let customTitle { Text(customTitle).font(titleFont) }
            Text(colorValue.uppercased())
                .font(customTitle != nil ? titleFont.weight(.regular) : large ? .title2.weight(.semibold) : .callout.weight(.semibold))
        }
        .lineLimit(1)
        .foregroundStyle(ink)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(inset)
        .background(swatch(colorValue) ?? Theme.card)
    }

    private var codeCard: some View {
        let text = clip.text ?? clip.label
        let font = large ? largeCodeSize : codeSize
        return writing {
            GeometryReader { geo in
                let line = UIFont.monospacedSystemFont(ofSize: font, weight: .regular).lineHeight + 4
                let lines = max(1, Int(((geo.size.height + 4) / line).rounded(.down)))
                Text(highlightCode(text, maxLines: lines, isDark: isDark))
                    .font(.system(size: font, design: .monospaced))
                    .lineSpacing(4)
                    .fixedSize()
                    .frame(width: geo.size.width, height: geo.size.height, alignment: .topLeading)
                    .clipped()
                    .mask {
                        // Long lines run out instead of wrapping.
                        LinearGradient(stops: [.init(color: .black, location: 0), .init(color: .black, location: 0.82),
                                               .init(color: .clear, location: 1)], startPoint: .leading, endPoint: .trailing)
                    }
            }
        }
    }

    private var richCard: some View {
        writing {
            Text(parseRichHTML(clip.rich_html ?? "", fallback: clip.text ?? clip.label, baseSize: large ? 17 : 14.5, isDark: isDark))
                .foregroundStyle(Theme.ink)
                .lineSpacing(large ? 3 : 1)
        }
    }

    private var textCard: some View {
        let text = String((clip.text ?? clip.label).trimmingCharacters(in: .whitespacesAndNewlines).prefix(large ? 900 : 360))
        return writing {
            Text(text.isEmpty ? "(empty)" : text)
                .font(textFont(text))
                .foregroundStyle(Theme.ink)
                .lineSpacing(large ? 2 : 1)
        }
    }

    /// The fewer words, the larger they are.
    private func textFont(_ text: String) -> Font {
        let length = text.contains("\n") ? max(text.count, 90) : text.count
        if large {
            if length <= 44 { return .title2.weight(.semibold) }
            if length <= 120 { return .title3.weight(.medium) }
            return length <= 240 ? .body : .callout
        }
        if length <= 26 { return .title3.weight(.semibold) }
        return length <= 64 ? .body.weight(.medium) : .subheadline
    }

    // MARK: - Frames

    private func fill(_ picture: CardPicture) -> some View {
        Color.clear
            .overlay { Image(uiImage: picture.image).resizable().scaledToFill() }
            .clipped()
    }

    /// A picture, with a name under it when it has one.
    private func titled(_ title: String?, lines: Int, site: String? = nil, @ViewBuilder _ picture: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            picture()
            if let title {
                VStack(alignment: .leading, spacing: large ? 4 : 2) {
                    if let site { siteLine(site) }
                    Text(title)
                        .font(titleFont)
                        .foregroundStyle(Theme.ink)
                        .lineLimit(lines)
                        .multilineTextAlignment(.leading)
                }
                .padding(.horizontal, inset)
                .padding(.vertical, large ? 15 : 11)
                .layoutPriority(1)
            }
        }
    }

    /// Where a link leads, above its title.
    private func siteLine(_ site: String) -> some View {
        HStack(spacing: 5) {
            Image(systemName: "globe").imageScale(.small)
            Text(site).lineLimit(1)
        }
        .font(large ? .footnote : .caption)
        .foregroundStyle(Theme.ink2)
    }

    private func writing(@ViewBuilder _ body: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: large ? 12 : 7) {
            if let customTitle {
                Text(customTitle).font(titleFont).foregroundStyle(Theme.ink).lineLimit(1)
            }
            body()
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .padding(inset)
        // Leaves the corner to the star and the cloud.
        .padding(.trailing, clip.favorite || remote ? (large ? 16 : 12) : 0)
    }

    private func iconCard(title: String, site: String? = nil, truncation: Text.TruncationMode = .tail, @ViewBuilder icon: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Color.clear.overlay { icon() }
            VStack(alignment: .leading, spacing: large ? 4 : 2) {
                if let site { siteLine(site) }
                Text(title)
                    .font(titleFont)
                    .foregroundStyle(Theme.ink)
                    .lineLimit(site != nil && !large ? 1 : 2)
                    .truncationMode(truncation)
                    .multilineTextAlignment(.leading)
            }
            .layoutPriority(1)
        }
        .padding(inset)
    }

    private var spoken: String {
        var parts: [String]
        if isSealed {
            parts = [clip.label, "Protected"]
        } else {
            let kind = isVideo ? "Video" : isMedia ? "Photo" : isColor ? "Color" : clip.kind == "link" ? "Link"
                : clip.kind == "file" ? "File" : isCodeClip(clip) ? "Code" : "Text"
            parts = [kind, String(clip.label.prefix(200))]
        }
        if clip.favorite { parts.append("Favorite") }
        if remote { parts.append("In Google Drive") }
        return parts.joined(separator: ", ")
    }

    private func clean(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty else { return nil }
        return value
    }
}

extension ClipCard {
    init(_ clip: Clip, in model: ShelfModel, size: Size = .tile) {
        self.init(clip: clip, size: size, remote: model.cloudFileIsRemote(clip),
                  pictureID: "\(model.connected)-\(model.hasThumbnail(clip))",
                  load: { [weak model] in await model?.picture(of: clip, pixels: size == .feature ? 800 : 480) })
    }

    init(_ entry: Received, in model: ShelfModel) {
        self.init(clip: entry.asClip, load: { [weak model] in await model?.picture(of: entry, pixels: 480) })
    }
}

extension Received {
    /// What was sent to this phone, for a card.
    var asClip: Clip {
        Clip(id: item.id, kind: item.kind, text: item.text, url: item.kind == "link" ? item.text : nil,
             name: filename ?? item.name, mime: item.mime, size: item.size, created: item.created, updated: item.created,
             favorite: false, has_file: item.kind == "file", has_thumb: false)
    }
}

/// Something large that waits on the computer until it is asked for.
struct PendingCard: View {
    var item: OutboxItem
    var asked: Bool
    var download: () -> Void

    var body: some View {
        Button(action: download) {
            VStack(alignment: .leading, spacing: 0) {
                Color.clear.overlay {
                    if item.mime?.hasPrefix("video/") == true {
                        MetallicFileGlyph(symbol: "play.rectangle", size: 38)
                    } else {
                        MetallicFileGlyph(name: item.name, mime: item.mime, size: 38)
                    }
                }
                Text(item.name ?? "File")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.ink)
                    .lineLimit(1)
                    .truncationMode(.middle)
                HStack(spacing: 6) {
                    Text(asked ? "Waiting…" : ByteCountFormatter.string(fromByteCount: item.size, countStyle: .file))
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    Image(systemName: asked ? "clock" : "arrow.down")
                        .font(.footnote.weight(.bold))
                        .foregroundStyle(asked ? Theme.ink2 : Theme.onInk)
                        .frame(width: 28, height: 28)
                        .background(asked ? Theme.fill : Theme.ink, in: Circle())
                }
                .padding(.top, 3)
            }
            .padding([.horizontal, .top], 13)
            .padding(.bottom, 10)
            .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        }
        .buttonStyle(CardButtonStyle())
        .disabled(asked)
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("\(item.name ?? "File"), \(ByteCountFormatter.string(fromByteCount: item.size, countStyle: .file))")
        .accessibilityHint(asked ? "Waiting to download" : "Downloads it")
    }
}
