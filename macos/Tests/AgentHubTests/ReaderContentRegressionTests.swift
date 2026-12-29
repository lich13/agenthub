@testable import AgentHubCore
import AppKit
import Foundation
import SwiftUI
import XCTest

/// Reader behaviours that must hold across Markdown nesting, long timelines and saved plans.
@MainActor
final class ReaderContentRegressionTests: XCTestCase {
    private var pngDir: String? { ProcessInfo.processInfo.environment["AGENTHUB_SNAPSHOT_PNG_DIR"] }

    private func makeStore(_ transport: any RuntimeTransport = MockRuntimeTransport { _, _ in Data("{}".utf8) }) -> RuntimeConnectionStore {
        RuntimeConnectionStore(
            transport: transport,
            defaults: UserDefaults(suiteName: "com.lich13.agenthub.tests.reader.\(UUID().uuidString)")!
        )
    }

    private func descendants<T: NSView>(of view: NSView, as type: T.Type) -> [T] {
        view.subviews.flatMap { [$0 as? T].compactMap { $0 } + descendants(of: $0, as: type) }
    }

    private func configuredCell(
        _ kind: ConversationRowKind,
        coordinator: ConversationTableCoordinator,
        width: CGFloat = 640
    ) -> (cell: ConversationRowCellView, height: CGFloat) {
        let row = ConversationRowItem(id: "row-1", timelineId: "row-1", kind: kind)
        let height = coordinator.measureRowHeight(row, width: width)
        let cell = ConversationRowCellView(identifier: NSUserInterfaceItemIdentifier("RegressionCell"))
        cell.frame = NSRect(x: 0, y: 0, width: width + 80, height: height)
        cell.configure(item: row, leadingInset: 40, trailingInset: 40, contentWidth: width, highlighted: false, coordinator: coordinator)
        cell.layoutSubtreeIfNeeded()
        return (cell, height)
    }

    // MARK: - Nested Markdown

    private static let nestedMarkdown = """
    1. Install the tool

       ```sh
       agenthub-webd health
       ```

       Then check the table:

       | Key | Value |
       | --- | --- |
       | port | 8443 |

    2. Configure
       - outer bullet
         1. inner step one
         2. inner step two
       - [x] finished task
       - [ ] open task

    > Quote intro
    >
    > ```swift
    > let quoted = true
    > ```
    >
    > | Q | A |
    > | - | - |
    > | why | because |
    >
    > > inner quote

    - before rule

      ---

      after rule
    """

    func testNestedMarkdownKeepsBlocksNumbersCheckboxesAndIndent() throws {
        for (scheme, appearance) in [(ColorSchemeKind.light, NSAppearance.Name.aqua), (.dark, .darkAqua)] {
            let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
            coordinator.scheme = scheme
            let (cell, height) = configuredCell(
                .assistant(markdown: Self.nestedMarkdown, foldInstructions: false),
                coordinator: coordinator
            )
            let text = OffscreenRenderHelper.collectVisibleText(in: cell)
            for expected in [
                "agenthub-webd health", "8443", "1. inner step one", "2. inner step two", "☑ finished task", "☐ open task",
                "let quoted = true", "because", "inner quote", "after rule",
            ] {
                XCTAssertTrue(text.contains(expected), "Nested content lost: \(expected)")
            }
            XCTAssertEqual(descendants(of: cell, as: TableGridDocumentView.self).count, 2, "Tables in lists and quotes stay tables")

            // Views and the deterministic row height must agree, otherwise rows overlap or leave gaps.
            XCTAssertEqual(cell.containerStack.fittingSize.height + 16, height, accuracy: 1)

            let nestedLine = try XCTUnwrap(
                descendants(of: cell, as: ReaderSelectableTextView.self).first { $0.string.contains("inner step one") }?.textStorage
            )
            func headIndent(of needle: String) throws -> CGFloat {
                let location = (nestedLine.string as NSString).range(of: needle).location
                let style = try XCTUnwrap(nestedLine.attribute(.paragraphStyle, at: location, effectiveRange: nil) as? NSParagraphStyle)
                return style.headIndent
            }
            XCTAssertLessThan(try headIndent(of: "outer bullet"), try headIndent(of: "inner step one"), "Deeper levels indent further")

            _ = try OffscreenRenderHelper.renderNSView(
                stage(cell, scheme: scheme),
                size: cell.frame.size,
                appearance: appearance,
                pngPath: pngDir.map { "\($0)/nested-markdown-\(scheme.rawValue).png" }
            )
        }
    }

    // MARK: - Timeline rail

    private struct RailHost: View {
        final class Model: ObservableObject {
            @Published var entries: [TimelineEntry]
            @Published var activeId: String?
            init(_ entries: [TimelineEntry]) { self.entries = entries }
        }

        @ObservedObject var model: Model

        var body: some View {
            TimelineRailView(entries: model.entries, activeId: model.activeId, availableWidth: 800, onSelectEntry: { _ in })
        }
    }

    func testTimelineRailKeepsTicksMountedWhileScrollingLongSessions() throws {
        func entries(_ range: Range<Int>) -> [TimelineEntry] {
            range.map { TimelineEntry(id: "t-\($0)", title: "Prompt \($0)", preview: nil) }
        }
        let model = RailHost.Model(entries(0 ..< 400))
        let window = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 34, height: 480), styleMask: [.borderless], backing: .buffered, defer: false
        )
        let host = NSHostingView(rootView: RailHost(model: model))
        window.contentView = host
        defer { window.contentView = nil }

        func settle() {
            host.layoutSubtreeIfNeeded()
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
            host.layoutSubtreeIfNeeded()
        }
        func ticks(visibleOnly: Bool) -> [String] {
            descendants(of: host, as: NSView.self).filter { view in
                view.accessibilityLabel()?.hasPrefix("时间线：") == true && (!visibleOnly || !view.visibleRect.isEmpty)
            }.compactMap { $0.accessibilityLabel() }
        }
        settle()
        let scroll = try XCTUnwrap(descendants(of: host, as: NSScrollView.self).first)
        func scrollTo(_ y: CGFloat) {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
            scroll.reflectScrolledClipView(scroll.contentView)
            settle()
        }

        for tick in [150, 260, 390, 40] {
            scrollTo(min(CGFloat(tick) * 12, CGFloat(model.entries.count) * 12 - scroll.contentView.bounds.height))
            XCTAssertTrue(ticks(visibleOnly: true).contains("时间线：Prompt \(tick)"), "Tick \(tick) must be mounted when scrolled to")
            XCTAssertLessThanOrEqual(ticks(visibleOnly: false).count, 100, "Mounted markers stay bounded")
        }

        // Keyboard jumps reach entries outside the mounted window and keep focus on a visible tick.
        func press(_ keyCode: UInt16) throws {
            let focused = try XCTUnwrap(window.firstResponder as? NSView)
            focused.keyDown(with: try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                context: nil, characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: keyCode
            )))
            settle()
        }
        window.makeFirstResponder(try XCTUnwrap(descendants(of: host, as: NSView.self).first {
            $0.accessibilityLabel() == "时间线：Prompt 40"
        }))
        settle()
        for (keyCode, expected) in [(UInt16(119), 399), (126, 398), (115, 0), (125, 1)] {
            try press(keyCode)
            XCTAssertEqual((window.firstResponder as? NSView)?.accessibilityLabel(), "时间线：Prompt \(expected)")
            XCTAssertTrue(ticks(visibleOnly: true).contains("时间线：Prompt \(expected)"))
        }
        window.makeFirstResponder(nil)
        settle()
        model.activeId = "t-300"
        settle()
        XCTAssertTrue(ticks(visibleOnly: true).contains("时间线：Prompt 300"), "The rail follows the active prompt")

        // A refresh that appends a prompt must not blank the scrolled position.
        scrollTo(200 * 12)
        model.entries = entries(0 ..< 401)
        settle()
        XCTAssertTrue(ticks(visibleOnly: true).contains("时间线：Prompt 210"))

        // Switching to a shorter session clamps the scroll offset and the window together.
        model.entries = entries(0 ..< 60)
        settle()
        XCTAssertFalse(ticks(visibleOnly: true).isEmpty)
    }

    // MARK: - Native identifiers stay out of cards

    func testPlanAndQuestionCardsShowNoNativeIdentifiersOrEnglishLabels() throws {
        let question = { (id: String, header: String?) in
            UserInputQuestion(id: id, header: header, question: "部署到哪里？", options: [UserInputOption(label: "预发", description: nil)])
        }
        var ask = MessageBlock(id: "ask", role: "assistant", kind: "request_user_input", callId: "call_native", turnId: "turn_native")
        ask.questions = [question("q_native", nil)]
        var single = MessageBlock(id: "reply", role: "assistant", kind: "request_user_input_result", status: "completed")
        single.questions = [question("q_native", nil)]
        single.answers = [UserInputAnswer(questionId: "q_native", answers: ["预发"])]
        var several = single
        several.id = "replies"
        several.questions = [question("q_one", "环境"), question("q_two", nil)]
        several.answers = [
            UserInputAnswer(questionId: "q_one", answers: ["预发"]),
            UserInputAnswer(questionId: "q_two", answers: []),
            UserInputAnswer(questionId: "q_gone", answers: ["是"]),
        ]
        var plan = MessageBlock(id: "plan", role: "assistant", kind: "plan", text: "# 上线计划", turnId: "turn_native")
        plan.planStatus = "plan_state_native"

        let rows = ConversationRowBuilder.buildCodexRows(
            blocks: [ask, single, several, plan], showAllHistory: true, planFallbackTitle: "计划", subagentsSupported: true
        )
        XCTAssertEqual(rows.count, 4)
        for (scheme, appearance) in [(ColorSchemeKind.light, NSAppearance.Name.aqua), (.dark, .darkAqua)] {
            let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
            coordinator.scheme = scheme
            var texts: [[String]] = []
            let page = FlippedDocumentView(frame: NSRect(x: 0, y: 0, width: 720, height: 0))
            for row in rows {
                let (cell, height) = configuredCell(row.kind, coordinator: coordinator)
                XCTAssertLessThanOrEqual(cell.containerStack.fittingSize.height, height)
                texts.append(descendants(of: cell, as: NSTextField.self).map(\.stringValue))
                cell.frame.origin.y = page.frame.height
                page.addSubview(cell)
                page.frame.size.height += height
            }
            XCTAssertEqual(Array(texts[0].prefix(2)), ["提问", ""])
            XCTAssertEqual(Array(texts[1].prefix(2)), ["回答", "已完成"])
            XCTAssertTrue(texts[2].contains("环境") && texts[2].contains("问题 2") && texts[2].contains("未回答"))
            XCTAssertEqual(Array(texts[3].prefix(2)), ["计划", ""])
            let shown = texts.joined().joined(separator: "\n")
            XCTAssertNil(shown.range(of: "native|q_|Plan|Question", options: .regularExpression), shown)
            _ = try OffscreenRenderHelper.renderNSView(
                stage(page, scheme: scheme), size: page.frame.size, appearance: appearance,
                pngPath: pngDir.map { "\($0)/cards-\(scheme.rawValue).png" }
            )
        }
        XCTAssertEqual(
            ConversationViewModel.toolBlockDetailText(MessageBlock(id: "t", role: "tool", kind: "tool", text: "ok", input: "ls")),
            "输入\nls\n\n输出\nok"
        )
    }

    // MARK: - Saving a plan

    func testPlanSaveButtonWaitsForTheResultAndReportsFailure() async throws {
        let failing = LockedFlag(true)
        let coordinator = ConversationTableCoordinator(
            store: makeStore(MockRuntimeTransport { command, _ in
                guard command == "plans.save" else { return Data("{}".utf8) }
                if failing.value { throw URLError(.cannotWriteToFile) }
                return Data(#"{"filename":"plan.md"}"#.utf8)
            }),
            disclosureStore: ActivityDisclosureStore()
        )
        var notices: [String] = []
        var failures: [String] = []
        coordinator.onCopyFeedback = { notices.append($0) }
        coordinator.onActionFailure = { failures.append($0) }
        let (cell, _) = configuredCell(.plan(markdown: "# Plan", statusText: "", fallbackTitle: "Plan"), coordinator: coordinator)
        let button = try XCTUnwrap(
            descendants(of: cell, as: IconFeedbackActionButton.self).first { $0.toolTip == "下载计划 Markdown" }
        )

        button.handleClick()
        XCTAssertNil(button.feedback, "Nothing is confirmed before the file is written")
        try await waitUntil { button.feedback != nil }
        XCTAssertEqual(button.feedback, .failure)
        XCTAssertEqual(failures, ["保存失败，请重试。"])
        XCTAssertEqual(notices, [])

        failing.value = false
        button.handleClick()
        try await waitUntil { button.feedback == .success }
        XCTAssertEqual(notices, ["已保存到下载文件夹"])
    }

    private final class LockedFlag: @unchecked Sendable {
        private let lock = NSLock()
        private var stored: Bool
        init(_ value: Bool) { stored = value }
        var value: Bool {
            get { lock.withLock { stored } }
            set { lock.withLock { stored = newValue } }
        }
    }

    private func waitUntil(_ condition: () -> Bool) async throws {
        for _ in 0 ..< 200 where !condition() {
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertTrue(condition(), "Timed out")
    }

    // MARK: - Keyboard focus

    func testTogglingADisclosureKeepsKeyboardFocusOnItsHeader() throws {
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        coordinator.sessionScopeKey = "local::codex::focus"
        let (scroll, table) = makeTable(coordinator)
        let window = UnconstrainedOffscreenWindow(
            contentRect: scroll.frame, styleMask: [.borderless], backing: .buffered, defer: false
        )
        window.contentView = scroll
        defer { window.contentView = nil }
        let rows = (0 ..< 3).map { index in
            ConversationRowItem(
                id: "think-\(index)", timelineId: "think-\(index)",
                kind: .thinking(title: "思考", text: "Line one\n\nLine two", running: false)
            )
        }
        coordinator.updateRowsPreservingAnchor(rows)
        func header() -> ReaderActionRowView? {
            descendants(of: table, as: ReaderActionRowView.self).first { $0.disclosureKey == "think-1" }
        }
        let closed = try XCTUnwrap(header())
        window.makeFirstResponder(closed)
        let closedHeight = table.rect(ofRow: 1).height
        for expanded in [true, false] {
            let focused = try XCTUnwrap(window.firstResponder as? ReaderActionRowView)
            focused.keyDown(with: try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                context: nil, characters: " ", charactersIgnoringModifiers: " ", isARepeat: false, keyCode: 49
            )))
            XCTAssertEqual(table.rect(ofRow: 1).height > closedHeight, expanded)
            let current = try XCTUnwrap(window.firstResponder as? ReaderActionRowView, "Focus must stay on the header")
            XCTAssertTrue(current === header())
            XCTAssertEqual(current.isAccessibilityExpanded(), expanded)
        }
    }

    private func makeTable(_ coordinator: ConversationTableCoordinator) -> (scroll: NSScrollView, table: NSTableView) {
        let frame = NSRect(x: 0, y: 0, width: 840, height: 600)
        let scroll = NSScrollView(frame: frame)
        let table = NSTableView(frame: frame)
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("MainCol"))
        column.width = frame.width
        table.addTableColumn(column)
        table.headerView = nil
        table.rowSizeStyle = .custom
        table.intercellSpacing = .zero
        scroll.documentView = table
        coordinator.scrollView = scroll
        coordinator.tableView = table
        coordinator.column = column
        table.dataSource = coordinator
        table.delegate = coordinator
        return (scroll, table)
    }

    // MARK: - Image attachments

    func testThumbnailsAreDownsampledCachedAndDroppedWithTheSession() async throws {
        let bitmap = try XCTUnwrap(NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: 1200, pixelsHigh: 600, bitsPerSample: 8, samplesPerPixel: 4,
            hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
        ))
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:])).base64EncodedString()
        let transport = MockRuntimeTransport { command, _ in
            command == "sessions.attachmentRead"
                ? Data(#"{"mimeType":"image/png","base64":"\#(png)"}"#.utf8)
                : Data("{}".utf8)
        }
        let coordinator = ConversationTableCoordinator(store: makeStore(transport), disclosureStore: ActivityDisclosureStore())
        coordinator.sessionScopeKey = "local::codex::s1"
        coordinator.sessionKey = "s1"
        let manager = coordinator.attachmentViewport
        manager.resetScope(coordinator.sessionScopeKey)
        let attachment = UserAttachment(id: "a1", name: "wide.png", kind: "image", path: nil, reason: nil)
        let message = UserMessageContent(id: "u1", text: "look", attachments: [attachment], contextBlocks: nil)
        let kind = ConversationRowKind.user(message: message, rawText: "look", attachmentsAsNamesOnly: false)
        func thumbnailButton() throws -> NSButton {
            let (cell, _) = configuredCell(kind, coordinator: coordinator)
            return try XCTUnwrap(descendants(of: cell, as: ActionButton.self).first { $0.frame.width == 96 })
        }

        let loading = try thumbnailButton()
        XCTAssertNil(loading.image, "Loading must not look like a broken image")
        XCTAssertEqual(loading.accessibilityLabel(), "图片附件：wide.png，正在加载")

        let key = coordinator.attachmentKey(messageId: "u1", attachmentId: "a1")
        let request = SessionAttachmentRequest(provider: .codex, sessionKey: "s1", messageId: "u1", attachmentId: "a1")
        manager.ensureLoaded(key: key, request: request, store: coordinator.store)
        try await waitUntil { manager.image(for: key) != nil }
        XCTAssertEqual(manager.image(for: key)?.size, NSSize(width: 192, height: 96), "Only a thumbnail is decoded")
        let loaded = try thumbnailButton()
        XCTAssertEqual(loaded.accessibilityLabel(), "图片附件：wide.png")

        var previewed: NSImage?
        coordinator.onPreviewImage = { _, image in previewed = image }
        loaded.performClick(nil)
        try await waitUntil { previewed != nil }
        XCTAssertEqual(previewed?.size, NSSize(width: 1200, height: 600), "The preview keeps the original resolution")

        // Scrolling away and back reuses the cache; a different session never does.
        manager.evictOutside(visibleKeys: [])
        XCTAssertEqual(manager.loadedCount, 0)
        manager.ensureLoaded(key: key, request: request, store: coordinator.store)
        XCTAssertEqual(manager.loadedCount, 1)
        XCTAssertEqual(transport.recordedCalls.count, 1)
        manager.resetScope("local::codex::s2")
        XCTAssertNil(manager.image(for: key))
    }

    private func stage(_ view: NSView, scheme: ColorSchemeKind) -> NSView {
        let stage = FlippedDocumentView(frame: NSRect(origin: .zero, size: view.frame.size))
        stage.wantsLayer = true
        stage.layer?.backgroundColor = DesignPalette.resolve(scheme: scheme, workspace: .codex).background.nsColor.cgColor
        stage.addSubview(view)
        return stage
    }
}
