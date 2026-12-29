import Foundation

// MARK: - UTF-16 Range & String Slicing Helpers

struct UTF16Range: Equatable, Sendable {
    var start: Int
    var end: Int

    init(start: Int, end: Int) {
        self.start = start
        self.end = end
    }
}

extension String {
    func utf16Substring(from start: Int, to end: Int) -> String {
        let ns = self as NSString
        let clampedStart = max(0, min(start, ns.length))
        let clampedEnd = max(clampedStart, min(end, ns.length))
        return ns.substring(with: NSRange(location: clampedStart, length: clampedEnd - clampedStart))
    }
}

// MARK: - VisibleMarkdown & Instruction Segments

struct InstructionSegment: Codable, Equatable, Sendable, Identifiable {
    var kind: String // "markdown" | "instructions"
    var id: String
    var text: String
    var lines: Int
    var bytes: Int

    init(kind: String, id: String, text: String, lines: Int, bytes: Int) {
        self.kind = kind
        self.id = id
        self.text = text
        self.lines = lines
        self.bytes = bytes
    }
}

extension String {
    func matches(_ pattern: NSRegularExpression) -> Bool {
        pattern.firstMatch(in: self, range: NSRange(startIndex..., in: self)) != nil
    }

    func replacing(_ pattern: NSRegularExpression, with template: String) -> String {
        pattern.stringByReplacingMatches(in: self, range: NSRange(startIndex..., in: self), withTemplate: template)
    }
}

enum MarkdownPatterns {
    static let headingPrefix = try! NSRegularExpression(pattern: "^#{1,6}\\s+")
    static let closingHashes = try! NSRegularExpression(pattern: "\\s+#+$")
    static let labelPunctuation = try! NSRegularExpression(pattern: "^[`*]+|[`*:]+$")
    static let trailingWhitespace = try! NSRegularExpression(pattern: "\\s+$")
    static let urlScheme = try! NSRegularExpression(pattern: "^[a-z][a-z0-9+.-]*:", options: [.caseInsensitive])
    static let fileName = try! NSRegularExpression(pattern: "^[^?#]+(?:/|\\.[\\p{L}\\d_-]+(?:[:#]|$))")
    static let lineFragment = try! NSRegularExpression(pattern: "#L\\d+(?:C\\d+)?(?:-L?C?\\d+(?:C\\d+)?)?$", options: [.caseInsensitive])
    static let lineSuffix = try! NSRegularExpression(pattern: ":\\d+(?::\\d+)?$")
    static let markdownLink = try! NSRegularExpression(pattern: "\\[([^\\]]+)\\]\\([^)]*\\)")
    static let htmlTag = try! NSRegularExpression(pattern: "<[^>]*>")
    static let emphasis = try! NSRegularExpression(pattern: "[*_`~]+")
    static let illegalFileCharacters = try! NSRegularExpression(pattern: "[\\x00-\\x1f\\x7f<>:\"/\\\\|?*]+")
    static let whitespace = try! NSRegularExpression(pattern: "\\s+")
    static let fileNameEdges = try! NSRegularExpression(pattern: "^[.\\s]+|[.\\s]+$")
    static let markdownExtension = try! NSRegularExpression(pattern: "\\.md$", options: [.caseInsensitive])
    static let semver = try! NSRegularExpression(pattern: #"^\d+\.\d+\.\d+(?:[-+].*)?$"#)
    static let proposedPlanTag = try! NSRegularExpression(pattern: "</?proposed_plan>")
    static let markdownBlockMarkers = try! NSRegularExpression(pattern: "^(#{1,6}\\s+|[-*+]\\s+|>\\s+|\\d+\\.\\s+)+")
    static let fileNameEnd = try! NSRegularExpression(pattern: "[.\\s]+$")
    static let reservedFileName = try! NSRegularExpression(pattern: "^(con|prn|aux|nul|com[1-9]|lpt[1-9])$", options: [.caseInsensitive])
    static let instructionLabels = [
        "^(?:[a-z]:[/\\\\]|[/\\\\]|\\.{1,2}[/\\\\]|~[/\\\\])(?:[^<>\\n]*[/\\\\])?agents\\.md$",
        "^(?:[\\w.-]+[/\\\\])+agents\\.md$",
        "^agents\\.md(?:\\s+instructions(?:\\s+for\\s+.+)?)?$",
    ].map { try! NSRegularExpression(pattern: $0, options: [.caseInsensitive]) }
    static let quoted = try! NSRegularExpression(pattern: "^( {4}| *\\t| {0,3}>)")
    static let indented = try! NSRegularExpression(pattern: "^( {4}| *\\t)")
    static let lines = try! NSRegularExpression(pattern: "[^\\n]*\\n|[^\\n]+$")
    static let fence = try! NSRegularExpression(pattern: "^ {0,3}(`{3,}|~{3,})(.*)")
    static let memoryTag = try! NSRegularExpression(
        pattern: "(?:<|&lt;)(\\/?)(oai-mem-citation|citation_entries|rollout_ids)(?:\\s+[^<>]*?)?\\s*(?:>|&gt;)",
        options: [.caseInsensitive]
    )
    static let memoryField = try! NSRegularExpression(
        pattern: "^[ \\t]*(?:[\"']memory_citation[\"']|memory_citation)[ \\t]*[:=][ \\t]*",
        options: [.caseInsensitive, .anchorsMatchLines]
    )
    static let pageMetadata = try! NSRegularExpression(pattern: "<external_codex_apps_open_page>([\\s\\S]*?)<\\/external_codex_apps_open_page>")
    static let selectedPageSnapshotMetadata = try! NSRegularExpression(
        pattern: "<external_codex_apps_selected_page_part_(\\d+)_of_(\\d+)>Companion Page snapshot part (\\d+) of (\\d+):([\\s\\S]*?)<\\/external_codex_apps_selected_page_part_(\\d+)_of_(\\d+)>"
    )
    static let instructionFile = try! NSRegularExpression(
        pattern: "(?:^|[\\s/\\\\`\"'(=:])agents\\.md(?=$|[\\s`\"'),:;\\]}>])",
        options: [.caseInsensitive]
    )
    static let instructionLines = try! NSRegularExpression(pattern: "[^\\n]*(?:\\n|$)")
    static let heading = try! NSRegularExpression(pattern: "^ {0,3}(#{1,6})\\s")
    static let openInstructions = try! NSRegularExpression(pattern: "^\\s*<INSTRUCTIONS>[ \\t]*(?:\\r?\\n|$)", options: [.caseInsensitive])
    static let closeInstructions = try! NSRegularExpression(pattern: "<\\/INSTRUCTIONS\\s*>", options: [.caseInsensitive])
    static let replyEnvelope = try! NSRegularExpression(
        pattern: "^[ \\t]{0,3}<send_user_message_question_reply>([\\s\\S]*?)<\\/send_user_message_question_reply>[ \\t]*(?=\\r?$)",
        options: [.anchorsMatchLines]
    )
    static let planHeading = try! NSRegularExpression(pattern: "^ {0,3}#\\s+(.+?)\\s*#*\\s*$", options: [.anchorsMatchLines])
    static let fileLinkSpan = try! NSRegularExpression(pattern: "(?:\\[([^\\]\\n]+)\\]\\(([^)\\s]+)\\))|(?:<(file:[^>\\s]+)>)")
}

enum VisibleMarkdownEngine {
    private static let utf8MemoryMarkers: [[UInt8]] = [
        Array("oai-mem-citation".utf8),
        Array("citation_entries".utf8),
        Array("rollout_ids".utf8),
        Array("memory_citation".utf8),
    ]
    private static let utf8PageMarker: [UInt8] = Array("external_codex_apps_".utf8)

    private static func containsASCIICaseInsensitiveBytes(_ buf: UnsafeBufferPointer<UInt8>, needleLower: [UInt8]) -> Bool {
        let nLen = needleLower.count
        guard nLen > 0, buf.count >= nLen else { return false }
        let firstLower = needleLower[0]
        let firstUpper = (firstLower >= 0x61 && firstLower <= 0x7A) ? (firstLower - 32) : firstLower
        let maxStart = buf.count - nLen
        var i = 0
        while i <= maxStart {
            let b = buf[i]
            if b == firstLower || b == firstUpper {
                var match = true
                var k = 1
                while k < nLen {
                    let hb = buf[i + k]
                    let lowerHb = (hb >= 0x41 && hb <= 0x5A) ? (hb + 32) : hb
                    if lowerHb != needleLower[k] {
                        match = false
                        break
                    }
                    k += 1
                }
                if match { return true }
            }
            i += 1
        }
        return false
    }

    private static func withUTF8Buffer(_ text: String, _ body: (UnsafeBufferPointer<UInt8>) -> Bool) -> Bool {
        if let res = text.utf8.withContiguousStorageIfAvailable(body) {
            return res
        }
        var copy = text
        return copy.withUTF8(body)
    }

    private static func mightContainMemoryMetadata(_ text: String) -> Bool {
        withUTF8Buffer(text) { buf in
            guard buf.count >= 11 else { return false }
            for marker in utf8MemoryMarkers {
                if containsASCIICaseInsensitiveBytes(buf, needleLower: marker) {
                    return true
                }
            }
            return false
        }
    }

    private static func mightContainAnyHiddenMetadata(_ text: String) -> Bool {
        withUTF8Buffer(text) { buf in
            guard buf.count >= 11 else { return false }
            if containsASCIICaseInsensitiveBytes(buf, needleLower: utf8PageMarker) {
                return true
            }
            for marker in utf8MemoryMarkers {
                if containsASCIICaseInsensitiveBytes(buf, needleLower: marker) {
                    return true
                }
            }
            return false
        }
    }

    static func literalMarkdownRanges(_ text: String, includeInline: Bool = true, includeQuotes: Bool = true) -> [UTF16Range] {
        let ns = text as NSString
        let total = ns.length
        if total == 0 { return [] }

        var ranges: [UTF16Range] = []
        let lineRegex = MarkdownPatterns.lines
        let fenceRegex = MarkdownPatterns.fence
        let indentedOrQuoteRegex = includeQuotes ? MarkdownPatterns.quoted : MarkdownPatterns.indented

        var fence: (marker: unichar, count: Int)?
        for match in lineRegex.matches(in: text, range: NSRange(location: 0, length: total)) {
            let lineRange = match.range
            let line = ns.substring(with: lineRange)
            let lineNS = line as NSString
            let markerMatch = fenceRegex.firstMatch(in: line, range: NSRange(location: 0, length: lineNS.length))
            let wasFenced = (fence != nil)

            if let activeFence = fence {
                if let m = markerMatch {
                    let markerStr = lineNS.substring(with: m.range(at: 1)) as NSString
                    let rest = lineNS.substring(with: m.range(at: 2)).trimmingCharacters(in: .whitespacesAndNewlines)
                    if markerStr.length >= activeFence.count && markerStr.character(at: 0) == activeFence.marker && rest.isEmpty {
                        fence = nil
                    }
                }
            } else if let m = markerMatch {
                let markerStr = lineNS.substring(with: m.range(at: 1)) as NSString
                fence = (marker: markerStr.character(at: 0), count: markerStr.length)
            }

            let isIndentedOrQuote = indentedOrQuoteRegex.firstMatch(in: line, range: NSRange(location: 0, length: lineNS.length)) != nil
            if wasFenced || markerMatch != nil || isIndentedOrQuote {
                ranges.append(UTF16Range(start: lineRange.location, end: lineRange.location + lineRange.length))
            }
        }

        ranges = mergeRanges(ranges)

        if includeInline {
            var inlineRanges: [UTF16Range] = []
            var cursor = 0
            let backtick: unichar = 0x60 // '`'
            while cursor < total {
                if let prot = protectedRange(ranges, at: cursor) {
                    cursor = prot.end
                    continue
                }
                if ns.character(at: cursor) != backtick {
                    cursor += 1
                    continue
                }
                var run = 1
                while cursor + run < total && ns.character(at: cursor + run) == backtick {
                    run += 1
                }
                var end = cursor + run
                var matched = false
                while end < total && protectedRange(ranges, at: end) == nil {
                    if ns.character(at: end) != backtick {
                        end += 1
                        continue
                    }
                    var next = 1
                    while end + next < total && ns.character(at: end + next) == backtick {
                        next += 1
                    }
                    if next == run {
                        inlineRanges.append(UTF16Range(start: cursor, end: end + next))
                        cursor = end + next
                        matched = true
                        break
                    }
                    end += next
                }
                if !matched {
                    cursor += run
                }
            }
            ranges.append(contentsOf: inlineRanges)
        }

        let codeAndQuote = mergeRanges(ranges)
        var comments: [UTF16Range] = []
        var commentCursor = 0
        while commentCursor < total {
            let openRange = ns.range(
                of: "<!--",
                options: [],
                range: NSRange(location: commentCursor, length: total - commentCursor)
            )
            if openRange.location == NSNotFound {
                break
            }
            if let prot = protectedRange(codeAndQuote, at: openRange.location) {
                commentCursor = prot.end
                continue
            }
            let searchStart = openRange.location + openRange.length
            let closeRange = ns.range(
                of: "-->",
                options: [],
                range: NSRange(location: searchStart, length: total - searchStart)
            )
            let end = closeRange.location != NSNotFound
                ? closeRange.location + closeRange.length
                : total
            comments.append(UTF16Range(start: openRange.location, end: end))
            commentCursor = end
        }
        if comments.isEmpty {
            return codeAndQuote
        }
        var combined = codeAndQuote
        combined.append(contentsOf: comments)
        return mergeRanges(combined)
    }

    static func memoryMetadataRanges(_ text: String, protectedRanges: [UTF16Range]? = nil) -> [UTF16Range] {
        guard mightContainMemoryMetadata(text) else {
            return []
        }
        let ns = text as NSString
        let total = ns.length

        if let data = text.data(using: .utf8),
           let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           json.count == 1,
           json["memory_citation"] != nil
        {
            return [UTF16Range(start: 0, end: total)]
        }

        let code = protectedRanges ?? literalMarkdownRanges(text, includeInline: true, includeQuotes: false)
        let isProtected = { (offset: Int) in
            code.contains { $0.start <= offset && offset < $0.end }
        }

        var ranges: [UTF16Range] = []
        var stack: [(name: String, start: Int)] = []
        let tagRegex = MarkdownPatterns.memoryTag
        for match in tagRegex.matches(in: text, range: NSRange(location: 0, length: total)) {
            let start = match.range.location
            let end = start + match.range.length
            if isProtected(start) && stack.isEmpty { continue }
            let slash = ns.substring(with: match.range(at: 1))
            let name = ns.substring(with: match.range(at: 2)).lowercased()
            if slash.isEmpty {
                stack.append((name: name, start: start))
            } else if let idx = stack.lastIndex(where: { $0.name == name }) {
                ranges.append(UTF16Range(start: stack[idx].start, end: end))
                stack.removeSubrange(idx...)
            } else {
                ranges.append(UTF16Range(start: start, end: end))
            }
        }
        for item in stack {
            ranges.append(UTF16Range(start: item.start, end: total))
        }

        let fieldRegex = MarkdownPatterns.memoryField
        for match in fieldRegex.matches(in: text, range: NSRange(location: 0, length: total)) {
            let start = match.range.location
            let matchText = ns.substring(with: match.range) as NSString
            var firstNonSpace = 0
            while firstNonSpace < matchText.length && (matchText.character(at: firstNonSpace) == 0x20 || matchText.character(at: firstNonSpace) == 0x09) {
                firstNonSpace += 1
            }
            if isProtected(start + firstNonSpace) || ranges.contains(where: { $0.start <= start && start < $0.end }) {
                continue
            }
            var end = start + match.range.length
            var depth = 0
            var quote: unichar = 0
            var escaped = false
            while end < total {
                let ch = ns.character(at: end)
                if escaped {
                    escaped = false
                    end += 1
                    continue
                }
                if quote != 0 {
                    if ch == 0x5C { escaped = true }
                    else if ch == quote { quote = 0 }
                } else if (ch == 0x22 || ch == 0x27) && (depth > 0 || end == start + match.range.length) {
                    quote = ch
                } else if ch == 0x7B || ch == 0x5B {
                    depth += 1
                } else if (ch == 0x7D || ch == 0x5D) && depth > 0 {
                    depth -= 1
                } else if ch == 0x0A && depth == 0 {
                    break
                }
                end += 1
            }
            ranges.append(UTF16Range(start: start, end: end))
        }

        return ranges.sorted { $0.start != $1.start ? $0.start < $1.start : $0.end > $1.end }
    }

    private static func pageMetadataRanges(_ text: String, protectedRanges: [UTF16Range]? = nil) -> [UTF16Range] {
        guard text.contains("external_codex_apps_") else { return [] }
        let ns = text as NSString
        let fullRange = NSRange(location: 0, length: ns.length)
        let literal = protectedRanges ?? literalMarkdownRanges(text, includeInline: true, includeQuotes: true)
        var ranges: [UTF16Range] = []

        if text.contains("external_codex_apps_open_page") {
            let regex = MarkdownPatterns.pageMetadata
            for match in regex.matches(in: text, range: fullRange) {
                let start = match.range.location
                let end = start + match.range.length
                if literal.contains(where: { $0.start < end && start < $0.end }) { continue }
                let inner = ns.substring(with: match.range(at: 1))
                guard let data = inner.data(using: .utf8),
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                      obj.count == 1,
                      let val = obj["page_id"],
                      (val is NSNull || val is String)
                else { continue }
                ranges.append(UTF16Range(start: start, end: end))
            }
        }

        if text.contains("external_codex_apps_selected_page_part_") {
            let snapRegex = MarkdownPatterns.selectedPageSnapshotMetadata
            for match in snapRegex.matches(in: text, range: fullRange) {
                let start = match.range.location
                let end = start + match.range.length
                if literal.contains(where: { $0.start < end && start < $0.end }) { continue }
                let openPart = ns.substring(with: match.range(at: 1))
                let openTotal = ns.substring(with: match.range(at: 2))
                let headPart = ns.substring(with: match.range(at: 3))
                let headTotal = ns.substring(with: match.range(at: 4))
                let closePart = ns.substring(with: match.range(at: 6))
                let closeTotal = ns.substring(with: match.range(at: 7))
                guard openPart == headPart,
                      openPart == closePart,
                      openTotal == headTotal,
                      openTotal == closeTotal,
                      let partNum = Int(openPart),
                      let totalNum = Int(openTotal),
                      partNum >= 1,
                      totalNum >= partNum
                else { continue }
                let jsonStr = ns.substring(with: match.range(at: 5)).trimmingCharacters(in: .whitespacesAndNewlines)
                guard let data = jsonStr.data(using: .utf8),
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                      obj["document_view"] != nil,
                      let pageVal = obj["page_id"],
                      (pageVal is NSNull || pageVal is String)
                else { continue }
                ranges.append(UTF16Range(start: start, end: end))
            }
        }
        return ranges
    }

    static func visibleMarkdown(_ text: String, protectedRanges: [UTF16Range]? = nil) -> String {
        guard mightContainAnyHiddenMetadata(text) else { return text }
        let ranges = (memoryMetadataRanges(text, protectedRanges: protectedRanges) + pageMetadataRanges(text, protectedRanges: protectedRanges))
            .sorted { $0.start != $1.start ? $0.start < $1.start : $0.end > $1.end }
        guard !ranges.isEmpty else { return text }
        let ns = text as NSString
        var result = ""
        var cursor = 0
        for r in ranges {
            if r.start > cursor {
                result += ns.substring(with: NSRange(location: cursor, length: r.start - cursor))
            }
            cursor = max(cursor, r.end)
        }
        if cursor < ns.length {
            result += ns.substring(with: NSRange(location: cursor, length: ns.length - cursor))
        }
        return result.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    static func isInstructionFileActivity(_ values: String?...) -> Bool {
        isInstructionFileActivity(values)
    }

    static func isInstructionFileActivity(_ values: [String?]) -> Bool {
        let regex = MarkdownPatterns.instructionFile
        return values.contains { value in
            guard let value, !value.isEmpty else { return false }
            let ns = value as NSString
            return regex.firstMatch(in: value, range: NSRange(location: 0, length: ns.length)) != nil
        }
    }

    private static func isInstructionLabel(_ line: String) -> Bool {
        var label = line.trimmingCharacters(in: .whitespacesAndNewlines)
        label = label.replacing(MarkdownPatterns.headingPrefix, with: "")
        label = label.replacing(MarkdownPatterns.closingHashes, with: "")
        label = label.replacing(MarkdownPatterns.labelPunctuation, with: "")
        let ns = label as NSString
        return MarkdownPatterns.instructionLabels.contains { re in
            return re.firstMatch(in: label, range: NSRange(location: 0, length: ns.length)) != nil
        }
    }

    static func instructionSegments(_ text: String) -> [InstructionSegment] {
        let ns = text as NSString
        let total = ns.length
        if text.range(of: "agents.md", options: .caseInsensitive) == nil {
            return [InstructionSegment(
                kind: "markdown",
                id: "text",
                text: text,
                lines: countLines(text),
                bytes: text.utf8.count
            )]
        }

        let code = literalMarkdownRanges(text, includeInline: false, includeQuotes: true)
        let lineRegex = MarkdownPatterns.instructionLines
        let allLines = lineRegex.matches(in: text, range: NSRange(location: 0, length: total)).compactMap { m -> (index: Int, text: String)? in
            guard m.range.length > 0 else { return nil }
            return (index: m.range.location, text: ns.substring(with: m.range))
        }
        let markers = allLines.filter { line in
            !code.contains(where: { $0.start <= line.index && line.index < $0.end }) && isInstructionLabel(line.text)
        }
        if markers.isEmpty {
            return [InstructionSegment(
                kind: "markdown",
                id: "text",
                text: text,
                lines: countLines(text),
                bytes: text.utf8.count
            )]
        }

        var result: [InstructionSegment] = []
        let add: (String, Int, Int) -> Void = { kind, start, end in
            guard end > start else { return }
            let val = text.utf16Substring(from: start, to: end)
            guard !val.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
            let trimmedEnd = val.replacing(MarkdownPatterns.trailingWhitespace, with: "")
            result.append(InstructionSegment(
                kind: kind,
                id: "\(kind):\(start)",
                text: val,
                lines: countLines(trimmedEnd),
                bytes: val.utf8.count
            ))
        }

        var cursor = 0
        let headingRegex = MarkdownPatterns.heading
        let openInstructionsRegex = MarkdownPatterns.openInstructions
        let closeInstructionsRegex = MarkdownPatterns.closeInstructions

        for marker in markers {
            let start = marker.index
            if start < cursor { continue }
            add("markdown", cursor, start)

            let markerNS = marker.text as NSString
            let depth = headingRegex.firstMatch(in: marker.text, range: NSRange(location: 0, length: markerNS.length))
                .map { $0.range(at: 1).length } ?? 0

            let nextLine = allLines.first { line in
                guard line.index > start,
                      !code.contains(where: { $0.start <= line.index && line.index < $0.end })
                else { return false }
                let lineNS = line.text as NSString
                let lineDepth = headingRegex.firstMatch(in: line.text, range: NSRange(location: 0, length: lineNS.length))
                    .map { $0.range(at: 1).length } ?? 7
                return lineDepth <= depth || isInstructionLabel(line.text)
            }
            var end = nextLine?.index ?? total

            let bodyStart = start + markerNS.length
            let tail = text.utf16Substring(from: bodyStart, to: total)
            let tailNS = tail as NSString
            if openInstructionsRegex.firstMatch(in: tail, range: NSRange(location: 0, length: tailNS.length)) != nil {
                let literal = literalMarkdownRanges(text, includeInline: true, includeQuotes: true)
                let closes = closeInstructionsRegex.matches(in: text, range: NSRange(location: 0, length: total))
                if let close = closes.first(where: { m in
                    m.range.location >= bodyStart && !literal.contains(where: { $0.start <= m.range.location && m.range.location < $0.end })
                }) {
                    end = close.range.location + close.range.length
                }
            }

            add("instructions", start, end)
            cursor = end
        }
        add("markdown", cursor, total)
        return result
    }

    private static func countLines(_ s: String) -> Int {
        var count = 1
        let ns = s as NSString
        var i = 0
        while i < ns.length {
            if ns.character(at: i) == 0x0A { count += 1 }
            i += 1
        }
        return count
    }

    fileprivate static func mergeRanges(_ input: [UTF16Range]) -> [UTF16Range] {
        let sorted = input.sorted { $0.start != $1.start ? $0.start < $1.start : $0.end < $1.end }
        var out: [UTF16Range] = []
        for r in sorted {
            if let last = out.last, last.end >= r.start {
                out[out.count - 1].end = max(last.end, r.end)
            } else {
                out.append(r)
            }
        }
        return out
    }

    private static func protectedRange(_ ranges: [UTF16Range], at offset: Int) -> UTF16Range? {
        var low = 0
        var high = ranges.count
        while low < high {
            let mid = (low + high) / 2
            if ranges[mid].end <= offset { low = mid + 1 }
            else { high = mid }
        }
        guard low < ranges.count, ranges[low].start <= offset else { return nil }
        return ranges[low]
    }
}

// MARK: - UserContext Projection & UserMessageSegments

struct UserMessageProjection: Equatable, Sendable {
    var text: String
    var contextBlocks: [UserContextBlock]

    init(text: String, contextBlocks: [UserContextBlock] = []) {
        self.text = text
        self.contextBlocks = contextBlocks
    }
}

enum UserMessageSegment: Equatable, Sendable, Identifiable {
    case text(id: String, text: String)
    case reply(id: String, question: String, answer: String)

    var id: String {
        switch self {
        case let .text(id, _): id
        case let .reply(id, _, _): id
        }
    }
}

enum UserContextEngine {
    private struct ParsedUserMessageCacheKey: Hashable {
        let utf8Count: Int
        let text: String
        let contextBlocks: [UserContextBlock]
    }

    private struct ParsedUserMessageCacheEntry {
        let projection: UserMessageProjection
        let segments: [UserMessageSegment]
    }

    private static let maxParsedCacheEntries = 256
    private static let maxParsedCacheEntryBytes = 262_144
    private static let maxParsedCacheTotalBytes = 8 * 1_048_576
    private static let cacheLock = NSLock()
    nonisolated(unsafe) private static var parsedCache = BoundedLRUCache<ParsedUserMessageCacheKey, ParsedUserMessageCacheEntry>(
        maxEntries: maxParsedCacheEntries,
        maxBytes: maxParsedCacheTotalBytes
    )

    private static func contextBlocksByteCount(_ blocks: [UserContextBlock]) -> Int {
        var total = 0
        for block in blocks {
            total += block.kind.utf8.count + block.text.utf8.count + 32
        }
        return total
    }

    private static func segmentsByteCount(_ segments: [UserMessageSegment]) -> Int {
        var total = 0
        for segment in segments {
            switch segment {
            case let .text(id, s):
                total += id.utf8.count + s.utf8.count + 16
            case let .reply(id, question, answer):
                total += id.utf8.count + question.utf8.count + answer.utf8.count + 32
            }
        }
        return total
    }

    static func _parsedCacheStatsForTesting() -> (count: Int, totalBytes: Int) {
        cacheLock.lock()
        defer { cacheLock.unlock() }
        return (parsedCache.count, parsedCache.totalBytes)
    }

    static func _resetParsedCacheForTesting() {
        cacheLock.lock()
        parsedCache.removeAll()
        cacheLock.unlock()
    }

    static func visibleContextText(_ text: String) -> String {
        let ranges = VisibleMarkdownEngine.literalMarkdownRanges(text, includeInline: true, includeQuotes: true)
        return VisibleMarkdownEngine.visibleMarkdown(text, protectedRanges: ranges)
    }

    /// The service has already moved context out of the request text; it leaves `contextBlocks` out
    /// when there is none, and anything tag-like still in the text is what the user wrote.
    static func projectAndSegmentUserMessage(
        _ text: String,
        contextBlocks: [UserContextBlock]? = nil
    ) -> (projection: UserMessageProjection, segments: [UserMessageSegment]) {
        let contextBlocks = contextBlocks ?? []
        let inputContextBytes = contextBlocksByteCount(contextBlocks)
        let inputBytes = text.utf8.count + inputContextBytes
        let key = ParsedUserMessageCacheKey(utf8Count: text.utf8.count, text: text, contextBlocks: contextBlocks)
        if inputBytes <= maxParsedCacheEntryBytes {
            cacheLock.lock()
            if let hit = parsedCache.value(forKey: key) {
                cacheLock.unlock()
                return (hit.projection, hit.segments)
            }
            cacheLock.unlock()
        }

        let proj = UserMessageProjection(text: text, contextBlocks: contextBlocks)
        let segs = computeUserMessageSegments(fromProjectedText: proj.text)

        let projectedBytes = proj.text.utf8.count
            + contextBlocksByteCount(proj.contextBlocks)
            + segmentsByteCount(segs)
        let entryBytes = inputBytes + projectedBytes + 128
        if inputBytes <= maxParsedCacheEntryBytes
            && projectedBytes <= maxParsedCacheEntryBytes
            && entryBytes <= maxParsedCacheTotalBytes
        {
            cacheLock.lock()
            parsedCache.setValue(
                ParsedUserMessageCacheEntry(projection: proj, segments: segs),
                forKey: key,
                cost: entryBytes
            )
            cacheLock.unlock()
        }
        return (proj, segs)
    }

    static func userMessageSegments(_ text: String) -> [UserMessageSegment] {
        projectAndSegmentUserMessage(text).segments
    }

    private static func computeUserMessageSegments(fromProjectedText projected: String) -> [UserMessageSegment] {
        let ns = projected as NSString
        let total = ns.length
        var result: [UserMessageSegment] = []
        var occurrences: [String: Int] = [:]

        let uniqueId: (String) -> String = { key in
            let count = occurrences[key, default: 0]
            occurrences[key] = count + 1
            return "\(key):\(count)"
        }

        let hasReplyTag = projected.contains("<send_user_message_question_reply>")
        let protectedRanges = hasReplyTag
            ? VisibleMarkdownEngine.literalMarkdownRanges(projected, includeInline: true, includeQuotes: true)
            : []
        let envelopeRegex = MarkdownPatterns.replyEnvelope

        var cursor = 0
        let addText: (Int) -> Void = { end in
            guard end > cursor else { return }
            let slice = (cursor == 0 && end == total)
                ? projected
                : ns.substring(with: NSRange(location: cursor, length: end - cursor))
            let cleaned = VisibleMarkdownEngine.visibleMarkdown(slice)
            if !cleaned.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                result.append(.text(id: "text:\(cursor)", text: cleaned))
            }
        }

        guard hasReplyTag else {
            addText(total)
            return result
        }

        struct ReplyEnvelopeItem: Decodable {
            let questionItemId: String
            let question: String
            let answer: String
        }

        for match in envelopeRegex.matches(in: projected, range: NSRange(location: 0, length: total)) {
            let start = match.range.location
            if protectedRanges.contains(where: { $0.start <= start && start < $0.end }) { continue }
            let rawJson = ns.substring(with: match.range(at: 1))
            guard let data = rawJson.data(using: .utf8),
                  let replies = try? JSONDecoder().decode([ReplyEnvelopeItem].self, from: data),
                  !replies.isEmpty,
                  replies.allSatisfy({ !$0.questionItemId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty })
            else { continue }

            addText(start)
            for reply in replies {
                result.append(.reply(
                    id: uniqueId("reply:\(reply.questionItemId)"),
                    question: VisibleMarkdownEngine.visibleMarkdown(reply.question),
                    answer: VisibleMarkdownEngine.visibleMarkdown(reply.answer)
                ))
            }
            cursor = start + match.range.length
        }
        addText(total)
        return result
    }
}

// MARK: - FilePath Links & Plan Export Filename

struct FileLinkTarget: Equatable, Sendable {
    var path: String
    var resolved: Bool

    init(path: String, resolved: Bool) {
        self.path = path
        self.resolved = resolved
    }
}

enum FileLinksAndPlanExport {
    static func normalizePath(_ raw: String) -> String {
        var parts: [String] = []
        for part in raw.split(separator: "/", omittingEmptySubsequences: true) {
            if part == "." { continue }
            if part == ".." {
                if !parts.isEmpty { parts.removeLast() }
            } else {
                parts.append(String(part))
            }
        }
        return "/" + parts.joined(separator: "/")
    }

    static func fileLinkTarget(_ href: String, cwd: String? = nil) -> FileLinkTarget? {
        var source = href.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !source.isEmpty,
              !containsControlCharacters(source),
              !source.hasPrefix("#"),
              !source.hasPrefix("//")
        else { return nil }

        if source.lowercased().hasPrefix("file:") {
            guard let comps = URLComponents(string: source) else { return nil }
            if let host = comps.host, !host.isEmpty && host != "localhost" { return nil }
            if comps.user != nil || comps.password != nil || comps.port != nil || comps.query != nil { return nil }
            source = comps.percentEncodedPath + (comps.percentEncodedFragment.map { "#\($0)" } ?? "")
        } else if source.matches(MarkdownPatterns.urlScheme) {
            return nil
        } else {
            let explicitRel = source.hasPrefix("/")
                || source.hasPrefix("./")
                || source.hasPrefix("../")
                || source.hasPrefix("~/")
            let looksLikeFile = source.matches(MarkdownPatterns.fileName)
            if !explicitRel && !looksLikeFile { return nil }
        }

        source = source.replacing(MarkdownPatterns.lineFragment, with: "")
        source = source.replacing(MarkdownPatterns.lineSuffix, with: "")
        if let decoded = source.removingPercentEncoding {
            source = decoded
        }
        guard !source.isEmpty, !containsControlCharacters(source) else { return nil }
        if source.hasPrefix("/") {
            return FileLinkTarget(path: normalizePath(source), resolved: true)
        }
        if !source.hasPrefix("~/"), let cwd, cwd.hasPrefix("/"), !containsControlCharacters(cwd) {
            return FileLinkTarget(path: normalizePath("\(cwd)/\(source)"), resolved: true)
        }
        return FileLinkTarget(path: source, resolved: false)
    }

    static func planFilename(markdown rawMarkdown: String, fallbackTitle rawFallback: String) -> String {
        let markdown = VisibleMarkdownEngine.visibleMarkdown(rawMarkdown)
        let fallback = VisibleMarkdownEngine.visibleMarkdown(rawFallback)

        var heading: String?
        let headingRegex = MarkdownPatterns.planHeading
        let ns = markdown as NSString
        if let match = headingRegex.firstMatch(in: markdown, range: NSRange(location: 0, length: ns.length)) {
            heading = ns.substring(with: match.range(at: 1))
        }
        let firstLine = markdown
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .first { !$0.isEmpty }
        let fallbackTitle: String? = fallback.isEmpty ? nil : fallback
        let selectedTitle: String = heading ?? (firstLine ?? (fallbackTitle ?? "计划"))
        let rawTitle: String = selectedTitle.replacing(MarkdownPatterns.headingPrefix, with: "")

        var title: String = rawTitle
        title = title.replacing(MarkdownPatterns.markdownLink, with: "$1")
        title = title.replacing(MarkdownPatterns.htmlTag, with: "")
        title = title.replacing(MarkdownPatterns.emphasis, with: "")
        title = title.replacing(MarkdownPatterns.illegalFileCharacters, with: " ")
        title = title.replacing(MarkdownPatterns.whitespace, with: " ")
        title = title.replacing(MarkdownPatterns.fileNameEdges, with: "")
        title = title.replacing(MarkdownPatterns.markdownExtension, with: "")

        var stem = ""
        for ch in title {
            let next = stem + String(ch)
            if next.utf8.count > 200 { break }
            stem = next
        }
        stem = stem.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacing(MarkdownPatterns.fileNameEnd, with: "")
        if stem.isEmpty { stem = "计划" }
        let reserved = stem.matches(MarkdownPatterns.reservedFileName)
        return "\(reserved ? "_\(stem)" : stem).md"
    }

    struct FileLinkSpan: Equatable, Sendable {
        var nsRange: NSRange
        var href: String
        var label: String
    }

    static func fileLinkSpans(_ text: String) -> [FileLinkSpan] {
        guard text.contains("[") || text.contains("<") else { return [] }
        let ns = text as NSString
        var out: [FileLinkSpan] = []
        // Match inline Markdown [label](href) and autolink <file:///...> outside code
        let regex = MarkdownPatterns.fileLinkSpan
        for m in regex.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
            if m.range(at: 1).location != NSNotFound, m.range(at: 2).location != NSNotFound {
                let label = ns.substring(with: m.range(at: 1))
                let href = ns.substring(with: m.range(at: 2))
                if fileLinkTarget(href) != nil {
                    out.append(FileLinkSpan(nsRange: m.range, href: href, label: label))
                }
            } else if m.range(at: 3).location != NSNotFound {
                let href = ns.substring(with: m.range(at: 3))
                if fileLinkTarget(href) != nil {
                    out.append(FileLinkSpan(nsRange: m.range, href: href, label: href))
                }
            }
        }
        return out
    }

    private static func containsControlCharacters(_ value: String) -> Bool {
        value.unicodeScalars.contains { $0.value <= 0x1F || $0.value == 0x7F }
    }
}
