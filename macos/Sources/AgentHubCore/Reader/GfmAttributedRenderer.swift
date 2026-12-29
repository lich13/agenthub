import AppKit
import Foundation

extension NSAttributedString.Key {
    static let agentHubBlockQuote = NSAttributedString.Key("AgentHubBlockQuote")
    static let agentHubInlineCode = NSAttributedString.Key("AgentHubInlineCode")
}

// MARK: - Rendered GFM Segment & Bounded 256-entry / 2 MiB Cache

enum GfmRenderedSegment {
    case prose(attributed: NSAttributedString)
    case codeBlock(language: String?, code: String)
    case table(alignments: [GfmAlignment], headers: [NSAttributedString], rows: [[NSAttributedString]])
    case thematicBreak
    case instructionsFold(id: String, text: String, lines: Int, bytes: Int)
    /// Blocks that need their own views inside a list item (`indent`) or a quote card (`quoted`).
    case container(indent: CGFloat, quoted: Bool, segments: [GfmRenderedSegment])

    /// Shared by measurement and view building so both agree on the nested column.
    static func containerLayout(
        indent: CGFloat,
        quoted: Bool,
        width: CGFloat
    ) -> (leading: CGFloat, contentWidth: CGFloat, verticalPadding: CGFloat) {
        guard quoted else {
            let leading = min(indent, max(0, width - 120))
            return (leading, max(120, width - leading), 0)
        }
        return (14, max(120, width - 26), 8)
    }
}

@MainActor
final class GfmLayoutCache {
    static let maxEntries = 256
    static let maxBytes = 2 * 1024 * 1024
    static let shared = GfmLayoutCache()
    private static let gfmDecoder = JSONDecoder()

    private struct CacheKey: Hashable {
        let scheme: ColorSchemeKind
        let workspace: WorkspaceId
        let foldInstructions: Bool
        let utf8Count: Int
        let cleaned: String
    }

    private var entries = BoundedLRUCache<CacheKey, [GfmRenderedSegment]>(
        maxEntries: maxEntries,
        maxBytes: maxBytes
    )
    var totalBytes: Int { entries.totalBytes }

    init() {}

    func getOrRender(
        markdown: String,
        foldInstructions: Bool,
        scheme: ColorSchemeKind,
        workspace: WorkspaceId,
        transport: any RuntimeTransport,
        alreadyCleaned: Bool = false
    ) -> [GfmRenderedSegment] {
        let cleaned = alreadyCleaned ? markdown : VisibleMarkdownEngine.visibleMarkdown(markdown)
        let key = CacheKey(
            scheme: scheme,
            workspace: workspace,
            foldInstructions: foldInstructions,
            utf8Count: cleaned.utf8.count,
            cleaned: cleaned
        )
        if let hit = entries.value(forKey: key) {
            return hit
        }

        let palette = DesignPalette.resolve(scheme: scheme, workspace: workspace)
        let (rendered, cacheable) = Self.buildSegments(
            cleaned: cleaned,
            foldInstructions: foldInstructions,
            palette: palette,
            transport: transport
        )
        let estBytes = max(64, cleaned.utf8.count * 3 + rendered.count * 96)
        if cacheable && estBytes <= Self.maxBytes {
            entries.setValue(rendered, forKey: key, cost: estBytes)
        }
        return rendered
    }

    func clear() {
        entries.removeAll()
    }

    func trim() {
        entries.trim(maxEntries: Self.maxEntries / 4, maxBytes: Self.maxBytes / 4)
    }

    private static func buildSegments(
        cleaned: String,
        foldInstructions: Bool,
        palette: DesignPalette,
        transport: any RuntimeTransport
    ) -> (segments: [GfmRenderedSegment], cacheable: Bool) {
        if cleaned.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return ([], true)
        }

        let topSlices: [InstructionSegment] = if foldInstructions {
            VisibleMarkdownEngine.instructionSegments(cleaned)
        } else {
            [InstructionSegment(kind: "markdown", id: "text", text: cleaned, lines: 1, bytes: cleaned.utf8.count)]
        }

        var output: [GfmRenderedSegment] = []
        var allDecoded = true
        for slice in topSlices {
            if slice.kind == "instructions" {
                output.append(.instructionsFold(
                    id: slice.id,
                    text: slice.text,
                    lines: slice.lines,
                    bytes: slice.bytes
                ))
                continue
            }
            let astData = transport.parseGfmMarkdown(slice.text)
            if !astData.isEmpty, let doc = try? gfmDecoder.decode(GfmDocument.self, from: astData) {
                output.append(contentsOf: GfmSegmentBuilder.render(doc.blocks, palette: palette))
            } else {
                allDecoded = false
                if !slice.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    output.append(contentsOf: GfmSegmentBuilder.render([.paragraph(inlines: [.text(slice.text)])], palette: palette))
                }
            }
        }
        return (output, allDecoded)
    }

    static func safeRenderableHref(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if FileLinksAndPlanExport.fileLinkTarget(trimmed) != nil {
            return trimmed
        }
        if trimmed.hasPrefix("#") {
            return trimmed
        }
        if let comps = URLComponents(string: trimmed),
           let scheme = comps.scheme?.lowercased(),
           ["https", "http", "mailto"].contains(scheme)
        {
            return trimmed
        }
        return nil
    }
}

// MARK: - GFM Blocks -> Segments

@MainActor
private struct GfmSegmentBuilder {
    private static let listIndent: CGFloat = 22
    private static let quoteIndent: CGFloat = 14
    private static let maxIndent = listIndent * 6

    private struct Context {
        var indent: CGFloat = 0
        var textColor: NSColor
        var leadingSpacing: CGFloat = 0
        var paragraphSpacing: CGFloat = 12
        /// Nothing follows these blocks, so the last one carries no trailing spacing.
        var isTail = true
    }

    private let palette: DesignPalette
    private var output: [GfmRenderedSegment] = []
    private var prose = NSMutableAttributedString()

    private init(palette: DesignPalette) {
        self.palette = palette
    }

    static func render(
        _ blocks: [GfmBlock],
        palette: DesignPalette,
        textColor: NSColor? = nil
    ) -> [GfmRenderedSegment] {
        var builder = GfmSegmentBuilder(palette: palette)
        builder.append(blocks, Context(textColor: textColor ?? palette.textPrimary.nsColor))
        builder.flushProse()
        return builder.output
    }

    private mutating func flushProse() {
        while prose.string.hasSuffix("\n") {
            prose.deleteCharacters(in: NSRange(location: prose.length - 1, length: 1))
        }
        guard prose.length > 0 else { return }
        output.append(.prose(attributed: prose))
        prose = NSMutableAttributedString()
    }

    private mutating func appendProse(_ attributed: NSAttributedString) {
        prose.append(attributed)
        prose.append(NSAttributedString(string: "\n"))
    }

    private mutating func appendSegment(_ segment: GfmRenderedSegment, _ context: Context) {
        flushProse()
        output.append(
            context.indent > 0
                ? .container(indent: context.indent, quoted: false, segments: [segment])
                : segment
        )
    }

    private mutating func append(_ blocks: [GfmBlock], _ context: Context) {
        for (index, block) in blocks.enumerated() {
            let isLast = context.isTail && index == blocks.count - 1
            let before = index == 0 ? context.leadingSpacing : 0

            switch block {
            case let .paragraph(inlines):
                appendProse(renderInlines(
                    inlines,
                    baseSize: 15,
                    baseWeight: .regular,
                    lineHeightMultiple: 1.65,
                    paragraphSpacingBefore: before,
                    paragraphSpacingAfter: isLast ? 0 : context.paragraphSpacing,
                    firstLineHeadIndent: context.indent,
                    headIndent: context.indent,
                    textColor: context.textColor
                ))

            case let .heading(level, inlines):
                let fontSize: CGFloat = switch level {
                case 1: 22
                case 2: 19
                default: 16
                }
                appendProse(renderInlines(
                    inlines,
                    baseSize: fontSize,
                    baseWeight: .semibold,
                    lineHeightMultiple: 1.4,
                    paragraphSpacingBefore: prose.length == 0 && index == 0 ? 0 : 20,
                    paragraphSpacingAfter: 10,
                    firstLineHeadIndent: context.indent,
                    headIndent: context.indent,
                    textColor: context.textColor
                ))

            case let .list(ordered, start, items):
                for (itemIndex, item) in items.enumerated() {
                    let isLastItem = itemIndex == items.count - 1
                    var itemContext = context
                    itemContext.isTail = isLast && isLastItem
                    itemContext.leadingSpacing = itemIndex == 0 ? before : 0
                    itemContext.paragraphSpacing = isLastItem ? context.paragraphSpacing : 4
                    let number = ordered ? "\(Int(start ?? 1) + itemIndex). " : ""
                    let marker = item.checked.map { $0 ? "☑ " : "☐ " } ?? (ordered ? "" : "• ")
                    appendListItem(item.blocks, marker: number + marker, itemContext)
                }

            case let .blockQuote(quoted):
                appendQuote(quoted, isFirst: prose.length == 0 && index == 0, isLast: isLast, context)

            case let .codeBlock(language, code):
                appendSegment(.codeBlock(language: language, code: code), context)

            case let .table(alignments, headers, rows):
                appendSegment(.table(
                    alignments: alignments,
                    headers: renderTableRow(headers, weight: .semibold, alignments, context),
                    rows: rows.map { renderTableRow($0, weight: .regular, alignments, context) }
                ), context)

            case .thematicBreak:
                appendSegment(.thematicBreak, context)
            }
        }
    }

    private mutating func appendListItem(_ blocks: [GfmBlock], marker: String, _ context: Context) {
        var firstLine: [GfmInline] = [.text(marker)]
        var rest = blocks[...]
        switch blocks.first {
        case let .paragraph(inlines):
            firstLine += inlines
            rest = rest.dropFirst()
        case let .heading(_, inlines):
            firstLine.append(.strong(inlines))
            rest = rest.dropFirst()
        default:
            break
        }

        var content = context
        content.indent = min(Self.maxIndent, context.indent + Self.listIndent)
        content.leadingSpacing = 0
        appendProse(renderInlines(
            firstLine,
            baseSize: 15,
            baseWeight: .regular,
            lineHeightMultiple: 1.65,
            paragraphSpacingBefore: context.leadingSpacing,
            paragraphSpacingAfter: rest.isEmpty ? (context.isTail ? 0 : context.paragraphSpacing) : 4,
            firstLineHeadIndent: content.indent - 14,
            headIndent: content.indent,
            textColor: context.textColor
        ))
        append(Array(rest), content)
    }

    private mutating func appendQuote(_ blocks: [GfmBlock], isFirst: Bool, isLast: Bool, _ context: Context) {
        let color = palette.textSecondary.nsColor
        // Only prose outside a list can share the surrounding text view's full-width quote card.
        guard context.indent == 0, blocks.allSatisfy(Self.isProse) else {
            let segments = Self.render(blocks, palette: palette, textColor: color)
            guard !segments.isEmpty else { return }
            flushProse()
            let quote = GfmRenderedSegment.container(indent: 0, quoted: true, segments: segments)
            output.append(
                context.indent > 0 ? .container(indent: context.indent, quoted: false, segments: [quote]) : quote
            )
            return
        }
        let start = prose.length
        for (index, block) in blocks.enumerated() {
            let isLastBlock = index == blocks.count - 1
            append([block], Context(
                indent: Self.quoteIndent,
                textColor: color,
                leadingSpacing: index == 0 && !isFirst ? 4 : 0,
                paragraphSpacing: isLastBlock ? 12 : 8,
                isTail: isLast && isLastBlock
            ))
        }
        let length = prose.length - start - 1
        guard length > 0 else { return }
        prose.addAttribute(.agentHubBlockQuote, value: true, range: NSRange(location: start, length: length))
    }

    private static func isProse(_ block: GfmBlock) -> Bool {
        switch block {
        case .paragraph, .heading: true
        case let .list(_, _, items): items.allSatisfy { $0.blocks.allSatisfy(isProse) }
        case .codeBlock, .blockQuote, .table, .thematicBreak: false
        }
    }

    private func renderTableRow(
        _ cells: [[GfmInline]],
        weight: NSFont.Weight,
        _ alignments: [GfmAlignment],
        _ context: Context
    ) -> [NSAttributedString] {
        cells.enumerated().map { column, inlines in
            renderInlines(
                inlines,
                baseSize: 13,
                baseWeight: weight,
                lineHeightMultiple: 1.4,
                paragraphSpacingBefore: 0,
                paragraphSpacingAfter: 0,
                firstLineHeadIndent: 0,
                headIndent: 0,
                alignment: Self.nsTextAlignment(for: column < alignments.count ? alignments[column] : .none),
                textColor: context.textColor
            )
        }
    }

    private static func nsTextAlignment(for alignment: GfmAlignment) -> NSTextAlignment {
        switch alignment {
        case .left, .none: .left
        case .center: .center
        case .right: .right
        }
    }

    private func renderInlines(
        _ inlines: [GfmInline],
        baseSize: CGFloat,
        baseWeight: NSFont.Weight,
        lineHeightMultiple: CGFloat,
        paragraphSpacingBefore: CGFloat,
        paragraphSpacingAfter: CGFloat,
        firstLineHeadIndent: CGFloat,
        headIndent: CGFloat,
        alignment: NSTextAlignment = .left,
        textColor: NSColor
    ) -> NSAttributedString {
        var para = NSMutableParagraphStyle()
        let exactLineHeight = (baseSize * lineHeightMultiple * 10.0).rounded() / 10.0
        para.minimumLineHeight = exactLineHeight
        para.maximumLineHeight = exactLineHeight
        para.paragraphSpacingBefore = paragraphSpacingBefore
        para.paragraphSpacing = paragraphSpacingAfter
        para.firstLineHeadIndent = firstLineHeadIndent
        para.headIndent = headIndent
        para.alignment = alignment
        // A line break starts a new TextKit paragraph; keep it under the text, not under the list marker.
        let continuation = para.mutableCopy() as! NSMutableParagraphStyle
        continuation.paragraphSpacingBefore = 0
        continuation.firstLineHeadIndent = headIndent

        let result = NSMutableAttributedString()

        func appendList(
            _ list: [GfmInline],
            bold: Bool,
            italic: Bool,
            strike: Bool,
            linkURL: String?
        ) {
            for item in list {
                switch item {
                case let .text(str):
                    let weight: NSFont.Weight = bold ? .semibold : baseWeight
                    var font = DesignFonts.nsBodyFont(size: baseSize, weight: weight)
                    if italic {
                        font = NSFontManager.shared.convert(font, toHaveTrait: .italicFontMask)
                    }
                    var attrs: [NSAttributedString.Key: Any] = [
                        .font: font,
                        .foregroundColor: linkURL != nil ? palette.accent.nsColor : textColor,
                        .paragraphStyle: para,
                    ]
                    if strike {
                        attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
                    }
                    if let linkURL {
                        attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
                        // Preserve literal source href string so file paths never invent a web origin
                        attrs[.link] = linkURL
                    }
                    result.append(NSAttributedString(string: str, attributes: attrs))

                case let .code(codeStr):
                    var attrs: [NSAttributedString.Key: Any] = [
                        .font: DesignFonts.nsMonoFont(size: max(12, baseSize - 2), weight: .regular),
                        .foregroundColor: linkURL != nil ? palette.accent.nsColor : palette.textPrimary.nsColor,
                        .agentHubInlineCode: palette.hover.nsColor,
                        .paragraphStyle: para,
                    ]
                    if strike {
                        attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
                    }
                    if let linkURL {
                        attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
                        attrs[.link] = linkURL
                    }
                    result.append(NSAttributedString(string: "\u{202F}\(codeStr)\u{202F}", attributes: attrs))

                case let .strong(children):
                    appendList(children, bold: true, italic: italic, strike: strike, linkURL: linkURL)

                case let .emphasis(children):
                    appendList(children, bold: bold, italic: true, strike: strike, linkURL: linkURL)

                case let .strikethrough(children):
                    appendList(children, bold: bold, italic: italic, strike: true, linkURL: linkURL)

                case let .link(url, _, children):
                    let safeHref = GfmLayoutCache.safeRenderableHref(url)
                    appendList(children, bold: bold, italic: italic, strike: strike, linkURL: safeHref)
                    if let safeHref, FileLinksAndPlanExport.fileLinkTarget(safeHref) != nil {
                        result.append(NSAttributedString(string: "\u{202F}", attributes: [
                            .font: DesignFonts.nsBodyFont(size: baseSize, weight: baseWeight),
                            .paragraphStyle: para,
                        ]))
                        let attachment = NSTextAttachment()
                        attachment.image = LucideVectorCatalog.nsImage(
                            for: .copy,
                            size: 13,
                            color: palette.textMuted.nsColor
                        )
                        attachment.bounds = NSRect(x: 0, y: -2, width: 13, height: 13)
                        let iconStr = NSMutableAttributedString(attachment: attachment)
                        iconStr.addAttributes([
                            .link: "agenthub-copy-file:\(safeHref)",
                            .paragraphStyle: para,
                        ], range: NSRange(location: 0, length: iconStr.length))
                        result.append(iconStr)
                    }

                case let .image(url, alt, _):
                    let label = alt.isEmpty ? url : "[\(alt)]"
                    let attrs: [NSAttributedString.Key: Any] = [
                        .font: DesignFonts.nsBodyFont(size: 13, weight: .medium),
                        .foregroundColor: palette.accent.nsColor,
                        .paragraphStyle: para,
                    ]
                    result.append(NSAttributedString(string: label, attributes: attrs))

                case .softBreak, .hardBreak:
                    result.append(NSAttributedString(string: "\n", attributes: [
                        .font: DesignFonts.nsBodyFont(size: baseSize, weight: baseWeight),
                        .paragraphStyle: para,
                    ]))
                    para = continuation
                }
            }
        }

        appendList(inlines, bold: false, italic: false, strike: false, linkURL: nil)
        return result
    }
}
