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

        func settle(until reached: () -> Bool = { true }) {
            let deadline = Date().addingTimeInterval(3)
            repeat {
                host.layoutSubtreeIfNeeded()
                RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
                host.layoutSubtreeIfNeeded()
            } while !reached() && Date() < deadline
        }
        func ticks(visibleOnly: Bool) -> [String] {
            descendants(of: host, as: NSView.self).filter { view in
                view.accessibilityLabel()?.hasPrefix("时间线：") == true && (!visibleOnly || !view.visibleRect.isEmpty)
            }.compactMap { $0.accessibilityLabel() }
        }
        settle()
        let scroll = try XCTUnwrap(descendants(of: host, as: NSScrollView.self).first)
        func shows(_ tick: Int) -> Bool { ticks(visibleOnly: true).contains("时间线：Prompt \(tick)") }
        func scrollTo(_ y: CGFloat, showing tick: Int) {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
            scroll.reflectScrolledClipView(scroll.contentView)
            settle { shows(tick) }
        }

        for tick in [150, 260, 390, 40] {
            scrollTo(min(CGFloat(tick) * 12, CGFloat(model.entries.count) * 12 - scroll.contentView.bounds.height), showing: tick)
            XCTAssertTrue(shows(tick), "Tick \(tick) must be mounted when scrolled to")
            XCTAssertLessThanOrEqual(ticks(visibleOnly: false).count, 100, "Mounted markers stay bounded")
        }

        // Keyboard jumps reach entries outside the mounted window and keep focus on a visible tick.
        func focusedLabel() -> String? { (window.firstResponder as? NSView)?.accessibilityLabel() }
        func press(_ keyCode: UInt16, expecting tick: Int) throws {
            let focused = try XCTUnwrap(window.firstResponder as? NSView)
            focused.keyDown(with: try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                context: nil, characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: keyCode
            )))
            settle { focusedLabel() == "时间线：Prompt \(tick)" && shows(tick) }
        }
        window.makeFirstResponder(try XCTUnwrap(descendants(of: host, as: NSView.self).first {
            $0.accessibilityLabel() == "时间线：Prompt 40"
        }))
        settle()
        for (keyCode, expected) in [(UInt16(119), 399), (126, 398), (115, 0), (125, 1)] {
            try press(keyCode, expecting: expected)
            XCTAssertEqual(focusedLabel(), "时间线：Prompt \(expected)")
            XCTAssertTrue(shows(expected))
        }
        window.makeFirstResponder(nil)
        settle()
        model.activeId = "t-300"
        settle { shows(300) }
        XCTAssertTrue(shows(300), "The rail follows the active prompt")

        // A refresh that appends a prompt must not blank the scrolled position.
        scrollTo(200 * 12, showing: 210)
        model.entries = entries(0 ..< 401)
        settle()
        XCTAssertTrue(shows(210))

        // Switching to a shorter session clamps the scroll offset and the window together.
        model.entries = entries(0 ..< 60)
        settle { !ticks(visibleOnly: true).isEmpty }
        XCTAssertFalse(ticks(visibleOnly: true).isEmpty)
    }

    // MARK: - Heights

    func testLongToolOutputIsCappedButScrollsToItsLastLine() throws {
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        for lineCount in [1, 11, 12, 13, 600] {
            let text = (0 ..< lineCount).map { "\($0) " + String(repeating: "wrapped output ", count: $0 % 9) }.joined(separator: "\n")
            let command = ExecutionCommand(
                id: "cmd", sourceIds: [], title: "ls", status: .completed, sections: [ExecutionSection(label: "", text: text)]
            )
            let group = ExecutionGroup(
                id: "group", mergedIds: [], commands: [command], kind: "command", provider: "Codex",
                running: false, recordedOnly: false, failedCount: 0, turnId: nil
            )
            for key in ["group", "cmd"] {
                coordinator.disclosureStore.setOpen(scope: coordinator.sessionScopeKey, stateKey: key, isOpen: true)
            }
            let (cell, _) = configuredCell(.executionGroup(group), coordinator: coordinator)
            let document = try XCTUnwrap(descendants(of: cell, as: ReaderSelectableTextView.self).first { $0.string == text })
            let box = try XCTUnwrap(document.enclosingScrollView)
            XCTAssertEqual(
                box.frame.height, ConversationTableCoordinator.measureMonospaceBoxHeight(text: text, width: box.frame.width), accuracy: 0.5
            )
            XCTAssertLessThanOrEqual(box.frame.height, 240)
            let layout = try XCTUnwrap(document.layoutManager)
            let lastLine = layout.boundingRect(
                forGlyphRange: NSRange(location: layout.numberOfGlyphs - 1, length: 1), in: try XCTUnwrap(document.textContainer)
            )
            XCTAssertLessThanOrEqual(lastLine.maxY + 22, document.frame.height + 0.5, "\(lineCount) lines: the last one is reachable")
            XCTAssertEqual(box.hasVerticalScroller, document.frame.height > box.contentView.bounds.height + 0.5)
        }
    }

    func testCachedHeightsNeverBelongToAnotherTextAtAReusedAddress() {
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        let attributes: [NSAttributedString.Key: Any] = [.font: DesignFonts.nsBodyFont(size: 15)]
        for index in 0 ..< 400 {
            autoreleasepool {
                let text = index.isMultiple(of: 2) ? String(repeating: "a", count: 40) : String(repeating: "a\n", count: 20)
                let attributed = NSAttributedString(string: text, attributes: attributes)
                let expected = max(22, ReaderSelectableTextView.measureHeight(attributed: attributed, width: 600))
                XCTAssertEqual(coordinator.cachedProseHeight(attributed: attributed, width: 600), expected)
                let table = coordinator.cachedTableLayout(headers: [attributed], rows: [], maxWidth: 600)
                XCTAssertEqual(
                    table.totalHeight,
                    ConversationTableCoordinator.measureTableLayout(headers: [attributed], rows: [], maxWidth: 600).totalHeight
                )
            }
        }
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

    func testFixedHeightRowsAreTallEnoughForTheirContent() {
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        for kind in [
            ConversationRowKind.historyCollapse(eyebrow: "较早消息", label: "12 条历史对话已折叠", expanded: false),
            .systemNotice(label: "hook", detail: "ok"),
            .subagent(SubagentActivity(agentId: "a1", name: "审查", status: "completed", available: true), supported: true),
            .subagent(SubagentActivity(agentId: "a1", name: "审查", status: "completed", available: true), supported: false),
        ] {
            let (cell, height) = configuredCell(kind, coordinator: coordinator)
            let content = cell.containerStack.convert(cell.containerStack.bounds, to: cell)
            XCTAssertTrue(cell.bounds.contains(content), "\(kind): \(content) in \(height)")
        }
    }

    // MARK: - Narrow windows

    func testStepTitlesStayOnOneLineInANarrowReader() throws {
        let rows = ConversationRowBuilder.buildClaudeRows(events: [
            ClaudeHistoryEvent(
                id: "thought", kind: "thinking",
                text: "先读取样式表并对比 `.claude-process-group` 与 `.execution-rows` 的层级，再决定是否合并。", status: "completed"
            ),
            ClaudeHistoryEvent(
                id: "cmd", kind: "tool_call", role: "Bash",
                text: "cargo test --locked --package agenthub-core --test user_context_regression -- --nocapture",
                callId: "c1", status: "failed", result: "boom"
            ),
        ])
        let row = try XCTUnwrap(rows.first)
        guard case let .processGroup(group) = row.kind else { return XCTFail("Expected one process group, got \(rows)") }
        for (scheme, appearance) in [(ColorSchemeKind.light, NSAppearance.Name.aqua), (.dark, .darkAqua)] {
            let disclosures = ActivityDisclosureStore()
            let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: disclosures)
            coordinator.scheme = scheme
            coordinator.sessionScopeKey = "local:codex:narrow"
            disclosures.setOpen(scope: coordinator.sessionScopeKey, stateKey: group.stateKey, isOpen: true)
            // The reader's share of a 760 pt window.
            let (cell, _) = configuredCell(row.kind, coordinator: coordinator, width: 236)
            let headers = descendants(of: cell, as: ReaderActionRowView.self)
            XCTAssertGreaterThanOrEqual(headers.count, 3)
            for header in headers {
                for label in descendants(of: header, as: NSTextField.self) {
                    let frame = label.convert(label.bounds, to: header)
                    XCTAssertLessThanOrEqual(frame.height, header.bounds.height, label.stringValue)
                    XCTAssertTrue(header.bounds.insetBy(dx: -1, dy: 0).contains(frame), label.stringValue)
                }
            }
            _ = try OffscreenRenderHelper.renderNSView(
                stage(cell, scheme: scheme), size: cell.frame.size, appearance: appearance,
                pngPath: pngDir.map { "\($0)/narrow-steps-\(scheme.rawValue).png" }
            )
        }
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
        coordinator.onCopyFeedback = { notice in
            if notice.isError { failures.append(notice.text) } else { notices.append(notice.text) }
        }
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

    private func makeTable(
        _ coordinator: ConversationTableCoordinator,
        in scroll: NSScrollView = NSScrollView(frame: NSRect(x: 0, y: 0, width: 840, height: 600))
    ) -> (scroll: NSScrollView, table: NSTableView) {
        let frame = scroll.frame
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

    // MARK: - Subagent drawer

    private actor ReplyGate {
        private var held: [String: [CheckedContinuation<Void, Never>]] = [:]
        private var closed: Set<String> = []
        func close(_ key: String) { closed.insert(key) }
        func open(_ key: String) {
            closed.remove(key)
            held.removeValue(forKey: key)?.forEach { $0.resume() }
        }
        func pass(_ key: String) async {
            guard closed.contains(key) else { return }
            await withCheckedContinuation { held[key, default: []].append($0) }
        }
    }

    private nonisolated static func subagentReply(_ agentId: String, blocks: Int, delegation: String? = nil) throws -> Data {
        let detail = ThreadDetail(
            summary: ThreadSummary(id: agentId, title: agentId, status: "Recent", messageCount: blocks),
            blocks: (0 ..< blocks).map {
                MessageBlock(id: "\(agentId)-\($0)", role: "assistant", kind: "agentMessage", text: "\(agentId) reply \($0)")
            },
            timeline: [],
            history: HistoryMetadata(epoch: agentId, revision: "\(blocks)"),
            totalBlocks: blocks,
            hasMoreBlocks: false
        )
        return try JSONEncoder().encode(SubagentDetailResponse(
            rootThreadId: "root", parentThreadId: "root",
            agent: SubagentActivity(agentId: agentId, name: agentId, status: "completed", available: true, delegation: delegation),
            detail: detail
        ))
    }

    func testGoingBackInTheSubagentDrawerShowsLoadedRowsAtTheSamePosition() async throws {
        let gate = ReplyGate()
        let extraReply = LockedFlag(false)
        let store = makeStore(MockRuntimeTransport { command, args in
            guard command == "threads.subagentDetail" else { return Data("{}".utf8) }
            let agentId = args.contains("agent-b") ? "agent-b" : "agent-a"
            await gate.pass(agentId)
            return try Self.subagentReply(agentId, blocks: agentId == "agent-b" ? 3 : (extraReply.value ? 41 : 40))
        })
        let agent = { (id: String) in SubagentActivity(agentId: id, name: id, status: "completed", available: true) }
        let window = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 420, height: 600), styleMask: [.borderless], backing: .buffered, defer: false
        )
        let host = NSHostingView(rootView: SubagentPanelView(
            store: store, provider: .codex, rootSessionKey: "root", collection: nil, initialAgent: agent("agent-a"),
            scheme: .light, workspace: .codex, onClose: {}
        ))
        window.contentView = host
        defer { window.contentView = nil }
        func table() -> NSTableView? { descendants(of: host, as: NSTableView.self).first }
        func scrollTop() -> CGFloat { table()?.enclosingScrollView?.contentView.bounds.origin.y ?? -1 }
        func goBack() throws {
            try XCTUnwrap(descendants(of: host, as: SubagentKeyTargetNSView.self).first).onActivate?()
        }
        try await waitUntil { table()?.numberOfRows == 40 }
        let coordinator = try XCTUnwrap(table()?.delegate as? ConversationTableCoordinator)
        XCTAssertTrue(coordinator.scrollToPositionKey("agent-a-12", reduceMotion: true))
        let position = scrollTop()

        // The child's reply arrives only after going back and must not replace the parent's rows.
        await gate.close("agent-a")
        await gate.close("agent-b")
        coordinator.onOpenSubagent?(agent("agent-b"))
        try await waitUntil { table()?.numberOfRows == 0 }
        try goBack()
        await gate.open("agent-b")
        try await waitUntil { (table()?.numberOfRows ?? 0) > 0 }
        XCTAssertEqual(table()?.numberOfRows, 40)
        XCTAssertEqual(coordinator.rows.first?.timelineId, "agent-a-0")
        XCTAssertEqual(scrollTop(), position, accuracy: 0.5)

        // The refresh then adds what changed meanwhile, without moving the reader.
        extraReply.value = true
        await gate.open("agent-a")
        try await waitUntil { table()?.numberOfRows == 41 }
        XCTAssertEqual(scrollTop(), position, accuracy: 0.5)
    }

    func testReaderKeepsHeightsAndPositionWhenItsTableIsRebuilt() async throws {
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        let rows = (0 ..< 40).map { index in
            ConversationRowItem(
                id: "row-\(index)", timelineId: "row-\(index)",
                kind: .assistant(markdown: String(repeating: "Reply \(index) wraps differently at other widths. ", count: 6), foldInstructions: false)
            )
        }
        let window = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 840, height: 600), styleMask: [.borderless], backing: .buffered, defer: false
        )
        let host = NSHostingView(rootView: AnyView(EmptyView()))
        window.contentView = host
        defer { window.contentView = nil }
        func show(_ visible: Bool) async throws {
            host.rootView = visible ? AnyView(ConversationReaderTableView(
                coordinator: coordinator, rows: rows, scheme: .light, workspace: .codex,
                sessionScopeKey: "local::codex::rebuilt", sessionProvider: .codex, sessionKey: "rebuilt"
            )) : AnyView(EmptyView())
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(nanoseconds: 30_000_000)
        }
        func table() throws -> NSTableView { try XCTUnwrap(descendants(of: host, as: NSTableView.self).first) }
        func scrollTop() throws -> CGFloat { try XCTUnwrap(table().enclosingScrollView).contentView.bounds.origin.y }

        try await show(true)
        let height = try table().rect(ofRow: 39).maxY
        XCTAssertTrue(coordinator.scrollToPositionKey("row-12", reduceMotion: true))
        let position = try scrollTop()
        let anchor = try XCTUnwrap(coordinator.captureScrollAnchor())

        try await show(false)
        coordinator.restoreAnchor(anchor, whenShowing: "local::codex::rebuilt")
        try await show(true)
        XCTAssertEqual(try table().rect(ofRow: 39).maxY, height, accuracy: 0.5, "Rows are measured for the new view's width")
        XCTAssertEqual(try scrollTop(), position, accuracy: 0.5)

        try await show(false)
        try await show(true)
        XCTAssertEqual(try table().rect(ofRow: 39).maxY, height, accuracy: 0.5)
        XCTAssertGreaterThan(try scrollTop(), position, "Without a requested position the newest rows are shown")
    }

    func testDrawerWithOpenDelegationRendersInBothSchemes() async throws {
        let delegation = (1 ... 20).map { "\($0). Check module \($0) and report what is missing." }.joined(separator: "\n")
        let store = makeStore(MockRuntimeTransport { command, _ in
            command == "threads.subagentDetail"
                ? try Self.subagentReply("agent-a", blocks: 4, delegation: delegation) : Data("{}".utf8)
        })
        for (scheme, appearance) in [(ColorSchemeKind.light, NSAppearance.Name.aqua), (.dark, .darkAqua)] {
            let window = UnconstrainedOffscreenWindow(
                contentRect: NSRect(x: 0, y: 0, width: 420, height: 600), styleMask: [.borderless], backing: .buffered, defer: false
            )
            let palette = DesignPalette.resolve(scheme: scheme, workspace: .codex)
            let host = NSHostingView(rootView: SubagentPanelView(
                store: store, provider: .codex, rootSessionKey: "root", collection: nil,
                initialAgent: SubagentActivity(agentId: "agent-a", name: "agent-a", status: "completed", available: true, delegation: delegation),
                scheme: scheme, workspace: .codex, onClose: {}
            ).environment(\.agentHubPalette, palette))
            window.appearance = NSAppearance(named: appearance)
            window.contentView = host
            defer { window.contentView = nil }
            func targets() -> [SubagentKeyTargetNSView] { descendants(of: host, as: SubagentKeyTargetNSView.self) }
            try await waitUntil { self.descendants(of: host, as: NSTableView.self).first?.numberOfRows == 4 }
            let table = try XCTUnwrap(descendants(of: host, as: NSTableView.self).first)
            let before = try XCTUnwrap(table.enclosingScrollView).frame.height
            let toggle = try XCTUnwrap(targets().last)
            toggle.onActivate?()
            try await waitUntil { (table.enclosingScrollView?.frame.height ?? 0) < before }
            window.makeFirstResponder(toggle)
            _ = try OffscreenRenderHelper.renderNSView(
                host, size: host.frame.size, appearance: appearance, bottomOriginRows: false,
                pngPath: pngDir.map { "\($0)/drawer-\(scheme.rawValue).png" }
            )
        }
    }

    func testDraggingTheWindowEdgeRemeasuresRowsAtIntervalsAndEndsAtTheFinalWidth() async throws {
        final class LiveResizingScrollView: NSScrollView {
            override var inLiveResize: Bool { true }
        }
        let coordinator = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        let (scroll, table) = makeTable(coordinator, in: LiveResizingScrollView(frame: NSRect(x: 0, y: 0, width: 840, height: 600)))
        coordinator.updateRowsPreservingAnchor((0 ..< 40).map { index in
            ConversationRowItem(
                id: "row-\(index)", timelineId: "row-\(index)",
                kind: .assistant(markdown: String(repeating: "Reply \(index) wraps when it gets narrow. ", count: 8), foldInstructions: false)
            )
        })
        func resize(to width: CGFloat) {
            scroll.setFrameSize(NSSize(width: width, height: 600))
            coordinator.scrollViewFrameDidChange(Notification(name: NSView.frameDidChangeNotification, object: scroll))
        }
        func contentHeight() -> CGFloat { table.rect(ofRow: 39).maxY }
        resize(to: 840)
        XCTAssertTrue(coordinator.scrollToPositionKey("row-20", reduceMotion: true))
        let anchor = try XCTUnwrap(coordinator.captureScrollAnchor())
        let wide = contentHeight()

        for width in stride(from: CGFloat(800), through: 480, by: -40) { resize(to: width) }
        XCTAssertEqual(contentHeight(), wide, "Frames right after a layout do not measure every row again")
        try await waitUntil { contentHeight() > wide }
        let settled = contentHeight()
        XCTAssertEqual(coordinator.captureScrollAnchor()?.timelineId, anchor.timelineId)
        XCTAssertEqual(try XCTUnwrap(coordinator.captureScrollAnchor()).deltaY, anchor.deltaY, accuracy: 0.5)

        let reference = ConversationTableCoordinator(store: makeStore(), disclosureStore: ActivityDisclosureStore())
        let (narrow, narrowTable) = makeTable(reference, in: NSScrollView(frame: NSRect(x: 0, y: 0, width: 480, height: 600)))
        reference.updateRowsPreservingAnchor(coordinator.rows)
        XCTAssertEqual(narrow.frame.width, scroll.frame.width)
        XCTAssertEqual(narrowTable.rect(ofRow: 39).maxY, settled, accuracy: 0.5, "The last frame of the drag is not lost")
    }

    func testDrawerKeyTargetShowsWhereKeyboardFocusIs() throws {
        let target = SubagentKeyTargetNSView(frame: NSRect(x: 0, y: 0, width: 30, height: 30))
        let window = UnconstrainedOffscreenWindow(
            contentRect: target.frame, styleMask: [.borderless], backing: .buffered, defer: false
        )
        window.contentView = target
        defer { window.contentView = nil }
        XCTAssertTrue(window.makeFirstResponder(target))
        XCTAssertGreaterThan(target.layer?.borderWidth ?? 0, 0)
        window.makeFirstResponder(nil)
        XCTAssertEqual(target.layer?.borderWidth, 0)
    }

    func testLongDelegationCanBeReadCompletely() throws {
        let text = (1 ... 40).map { "Step \($0)" }.joined(separator: "\n")
        let host = NSHostingView(rootView: SubagentDelegationTextView(text: text).frame(width: 392))
        host.frame = NSRect(x: 0, y: 0, width: 392, height: 400)
        let window = UnconstrainedOffscreenWindow(
            contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false
        )
        window.contentView = host
        defer { window.contentView = nil }
        host.layoutSubtreeIfNeeded()
        host.displayIfNeeded()
        XCTAssertLessThan(host.fittingSize.height, 160, "The conversation keeps most of the drawer")
        let scroll = try XCTUnwrap(descendants(of: host, as: NSScrollView.self).first)
        XCTAssertGreaterThan(try XCTUnwrap(scroll.documentView).frame.height, scroll.contentView.bounds.height * 3)
        let short = NSHostingView(rootView: SubagentDelegationTextView(text: "One line").frame(width: 392))
        XCTAssertLessThan(short.fittingSize.height, 24)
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
