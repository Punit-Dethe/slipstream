import SwiftUI
import UIKit

/// How long ago, in as few words as possible. Library times are milliseconds, Quick Send times are seconds.
func cardAge(_ created: Int64, now: Date = Date()) -> String {
    guard created > 0 else { return "" }
    let date = Date(timeIntervalSince1970: created > 10_000_000_000 ? TimeInterval(created) / 1000 : TimeInterval(created))
    let seconds = max(0, now.timeIntervalSince(date))
    if seconds < 60 { return "Now" }
    if seconds < 3600 { return "\(Int(seconds / 60)) min" }
    if seconds < 86400 { return "\(Int(seconds / 3600)) hr" }
    let days = Int(seconds / 86400)
    if days < 7 { return days == 1 ? "1 day" : "\(days) days" }
    let day = Date.FormatStyle.dateTime.day().month(.abbreviated)
    return date.formatted(Calendar.current.isDate(date, equalTo: now, toGranularity: .year) ? day : day.year())
}

/// One item as a card. The same card everywhere: large in Recent, small in a grid or a row.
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
    private var radius: CGFloat { large ? 26 : Theme.cardRadius }
    private var inset: CGFloat { large ? 20 : 13 }
    private var titleFont: Font { large ? .title3.weight(.semibold) : .subheadline.weight(.semibold) }
    private var footerFont: Font { large ? .footnote : .caption }

    private var isSealed: Bool { clip.isProtected && !clip.isOpened }
    private var isVideo: Bool { clip.mime?.hasPrefix("video/") == true }
    private var isMedia: Bool { clip.kind == "image" || clip.mime?.hasPrefix("image/") == true || isVideo }
    private var colorValue: String { (clip.color ?? clip.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
    private var isColor: Bool { clip.kind == "color" && swatch(colorValue) != nil }
    private var isFavicon: Bool {
        picture.map { isLinkFavicon(imageKind: clip.image_kind, image: $0.image) } ?? false
    }

    private var customTitle: String? { clean(clip.custom_title) }
    private var origin: [String] { [clean(clip.source), clean(cardAge(clip.created))].compactMap { $0 } }

    var body: some View {
        content
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.card)
            .clipShape(.rect(cornerRadius: radius, style: .continuous))
            .overlay {
                // A white picture or a white colour still ends somewhere on a white page.
                if !isSealed, isColor || (picture != nil && !isFavicon) {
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
            iconCard(title: clip.label, footer: [clip.custom_title == nil ? "Protected" : clip.title ?? "Protected"]) {
                MetallicFileGlyph(symbol: "lock", size: large ? 60 : 38)
            }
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

    // MARK: - Kinds

    private func pictureCard(_ picture: CardPicture) -> some View {
        Color.clear
            .overlay { Image(uiImage: picture.image).resizable().scaledToFill() }
            .overlay {
                if isVideo {
                    Image(systemName: "play.fill")
                        .font(.system(size: large ? 21 : 14, weight: .semibold))
                        .foregroundStyle(.primary)
                        .offset(x: large ? 2 : 1)
                        .frame(width: large ? 58 : 38, height: large ? 58 : 38)
                        .background(.ultraThinMaterial, in: Circle())
                }
            }
            .overlay(alignment: .bottom) {
                caption(title: customTitle ?? clean(clip.name) ?? clip.label, lines: 1, footer: origin,
                        ink: picture.darkInk ? .black : .white)
                    .padding(.top, large ? 74 : 46)
                    .background { Melt(color: Color(uiColor: picture.melt)) }
            }
            .clipped()
    }

    @ViewBuilder
    private var linkCard: some View {
        let host = clip.link?.host?.replacingOccurrences(of: "^www\\.", with: "", options: .regularExpression)
            ?? clip.url ?? clip.text ?? ""
        let title = customTitle ?? clean(clip.title)
        let footer = title == nil ? origin : [clean(host), clean(cardAge(clip.created))].compactMap { $0 }
        if let picture, !isFavicon {
            let melt = Color(uiColor: picture.melt)
            GeometryReader { geo in
                VStack(spacing: 0) {
                    Color.clear
                        .overlay { Image(uiImage: picture.image).resizable().scaledToFill() }
                        .clipped()
                        .overlay(alignment: .bottom) { Melt(color: melt).frame(height: geo.size.height * 0.2) }
                    caption(title: title ?? address(host), lines: 2, footer: footer, ink: picture.darkInk ? .black : .white)
                        .padding(.top, 2)
                }
            }
            .background(melt)
        } else {
            iconCard(title: title ?? address(host), footer: footer) {
                if let picture, isFavicon {
                    Image(uiImage: picture.image).resizable().scaledToFit()
                        .frame(width: large ? 60 : 38, height: large ? 60 : 38)
                        .clipShape(.rect(cornerRadius: large ? 13 : 9, style: .continuous))
                } else {
                    MetallicFileGlyph(symbol: "globe", size: large ? 60 : 38)
                }
            }
        }
    }

    /// The address as people read it, without its scheme.
    private func address(_ host: String) -> String {
        guard let link = clip.link, !host.isEmpty else { return clip.label }
        return link.path.count > 1 ? host + link.path : host
    }

    private var fileCard: some View {
        let name = clean(clip.name) ?? clip.label
        return iconCard(title: customTitle ?? name,
                        footer: [clean(fileFooter(name: name, mime: clip.mime, size: clip.size)), clean(cardAge(clip.created))].compactMap { $0 },
                        truncation: .middle) {
            if isMedia {
                MetallicFileGlyph(symbol: isVideo ? "play.rectangle" : "photo", size: large ? 60 : 38)
            } else {
                MetallicFileGlyph(name: name, mime: clip.mime, size: large ? 60 : 38)
            }
        }
    }

    private var colorCard: some View {
        let darkInk = useDarkTextOnCardColor(colorValue, isDarkBackground: isDark)
        return VStack(alignment: .leading, spacing: 0) {
            Spacer(minLength: 0)
            caption(title: customTitle ?? colorValue.uppercased(), lines: 1,
                    footer: customTitle == nil ? origin : [colorValue.uppercased(), clean(cardAge(clip.created))].compactMap { $0 },
                    ink: darkInk ? .black : .white, titleFont: large ? Font.title.weight(.semibold) : nil)
        }
        .background(swatch(colorValue) ?? Theme.card)
    }

    private var codeCard: some View {
        let text = clip.text ?? clip.label
        let font = large ? largeCodeSize : codeSize
        return writing(footer: [detectCodeLanguage(text), clean(cardAge(clip.created))].compactMap { $0 }) {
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
        writing(footer: origin) {
            Text(parseRichHTML(clip.rich_html ?? "", fallback: clip.text ?? clip.label, baseSize: large ? 19 : 14.5, isDark: isDark))
                .foregroundStyle(Theme.ink)
                .lineSpacing(large ? 3 : 1)
        }
    }

    private var textCard: some View {
        let text = String((clip.text ?? clip.label).trimmingCharacters(in: .whitespacesAndNewlines).prefix(large ? 900 : 360))
        return writing(footer: origin) {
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
            if length <= 44 { return .title.weight(.semibold) }
            if length <= 120 { return .title2.weight(.medium) }
            return length <= 240 ? .title3 : .body
        }
        if length <= 26 { return .title3.weight(.semibold) }
        return length <= 64 ? .body.weight(.medium) : .subheadline
    }

    // MARK: - Frames

    private func writing(footer: [String], @ViewBuilder _ body: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: large ? 14 : 9) {
            if let customTitle {
                Text(customTitle).font(titleFont).foregroundStyle(Theme.ink).lineLimit(1)
            }
            body()
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            footerRow(footer, ink: Theme.ink2, star: Theme.star)
        }
        .padding(inset)
    }

    private func iconCard(title: String, footer: [String], truncation: Text.TruncationMode = .tail,
                          @ViewBuilder icon: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Color.clear.overlay { icon() }
            VStack(alignment: .leading, spacing: large ? 5 : 3) {
                Text(title)
                    .font(titleFont)
                    .foregroundStyle(Theme.ink)
                    .lineLimit(2)
                    .truncationMode(truncation)
                    .multilineTextAlignment(.leading)
                footerRow(footer, ink: Theme.ink2, star: Theme.star)
            }
            .layoutPriority(1)
        }
        .padding(inset)
    }

    /// Words on a picture or a colour. `ink` is the one that can be read there.
    private func caption(title: String, lines: Int, footer: [String], ink: Color, titleFont: Font? = nil) -> some View {
        VStack(alignment: .leading, spacing: large ? 4 : 2) {
            Text(title)
                .font(titleFont ?? self.titleFont)
                .foregroundStyle(ink.opacity(0.94))
                .lineLimit(lines)
                .multilineTextAlignment(.leading)
            footerRow(footer, ink: ink.opacity(0.78), star: ink.opacity(0.9))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, inset)
        .padding(.bottom, inset - 1)
    }

    private func footerRow(_ parts: [String], ink: Color, star: Color) -> some View {
        HStack(spacing: 5) {
            Text(parts.joined(separator: " · ")).lineLimit(1)
            Spacer(minLength: 0)
            if remote { Image(systemName: "icloud").foregroundStyle(ink) }
            if clip.favorite { Image(systemName: "star.fill").foregroundStyle(star) }
        }
        .font(footerFont)
        .imageScale(.small)
        .foregroundStyle(ink)
    }

    private var spoken: String {
        var parts: [String]
        if isSealed {
            parts = [clip.label, "Protected"]
        } else {
            let kind = isVideo ? "Video" : isMedia ? "Photo" : isColor ? "Color" : clip.kind == "link" ? "Link"
                : clip.kind == "file" ? "File" : isCodeClip(clip) ? "Code" : "Text"
            parts = [kind, String(clip.label.prefix(200))] + origin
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

/// A picture's lower edge runs into its own colour, so that words can be read there without a dark shade.
struct Melt: View {
    var color: Color

    var body: some View {
        LinearGradient(stops: [
            .init(color: color.opacity(0), location: 0), .init(color: color.opacity(0.10), location: 0.12),
            .init(color: color.opacity(0.42), location: 0.28), .init(color: color.opacity(0.80), location: 0.43),
            .init(color: color.opacity(0.96), location: 0.58), .init(color: color, location: 0.72)
        ], startPoint: .top, endPoint: .bottom)
    }
}

extension ClipCard {
    init(_ clip: Clip, in model: ShelfModel, size: Size = .tile) {
        self.init(clip: clip, size: size, remote: model.cloudFileIsRemote(clip),
                  pictureID: "\(model.connected)-\(model.hasThumbnail(clip))",
                  load: { [weak model] in await model?.picture(of: clip, pixels: size == .feature ? 900 : 480) })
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
                Color.clear.overlay { MetallicFileGlyph(name: item.name, mime: item.mime, size: 38) }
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
