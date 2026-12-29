@testable import AgentHubCore
import AppKit
import SwiftUI
import XCTest

final class InlineSearchIMETests: XCTestCase {
    // MARK: - Inline Search/Rename Field Editor Pre-keyDown IME Guard & Async Search Race Protection

    @MainActor
    func testInlineSearchFieldEditorIMEGuardBlocksSubmitCancelAndArrowsDuringMarkedText() throws {
        var arrowMoves: [String] = []
        var submitted = 0
        var textVal = ""
        let binding = SwiftUI.Binding<String>(get: { textVal }, set: { textVal = $0 })
        let host = NSHostingView(
            rootView: IMEGuardedInlineTextField(
                text: binding,
                placeholder: "搜索",
                onSubmit: { submitted += 1 },
                onCancel: {},
                onMoveUp: { arrowMoves.append("up") },
                onMoveDown: { arrowMoves.append("down") }
            )
            .frame(width: 320, height: 28)
        )
        let win = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 360, height: 80), styleMask: [.titled], backing: .buffered, defer: false)
        host.frame = NSRect(x: 0, y: 0, width: 360, height: 80)
        win.contentView = host
        host.layoutSubtreeIfNeeded()

        func findTextField(_ root: NSView) -> IMEGuardedNSTextField? {
            if let tf = root as? IMEGuardedNSTextField { return tf }
            for sub in root.subviews {
                if let found = findTextField(sub) { return found }
            }
            return nil
        }
        let field = try XCTUnwrap(findTextField(host))
        win.makeFirstResponder(field)
        let editor = try XCTUnwrap(field.currentEditor() as? IMEFieldEditorTextView)

        // Active IME marked text -> Down/Return MUST NOT move search result selection or submit!
        editor.setMarkedText("zhong", selectedRange: NSRange(location: 5, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
        XCTAssertTrue(editor.hasMarkedText())
        let downEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: win.windowNumber, context: nil, characters: "", charactersIgnoringModifiers: "",
            isARepeat: false, keyCode: 125
        ))
        editor.keyDown(with: downEvent)
        XCTAssertTrue(arrowMoves.isEmpty, "Arrow key during IME candidate navigation must not move search list!")
        XCTAssertEqual(submitted, 0)

        // Commit IME composition -> Down arrow now navigates search results!
        editor.unmarkText()
        _ = field.delegate?.control?(field, textView: editor, doCommandBy: #selector(NSResponder.moveDown(_:)))
        XCTAssertEqual(arrowMoves, ["down"])
    }

    @MainActor
    func testSearchReturnSelectsLatestQueryAfterOlderResponseArrives() async throws {
        let first = expectation(description: "first query sent")
        let newer = expectation(description: "second query returned")
        let retired = expectation(description: "first query returned")
        let release = AsyncStream<Void>.makeStream()
        defer { release.continuation.finish() }
        let transport = MockRuntimeTransport { _, args in
            struct Request: Decodable { let request: SessionSearchRequest }
            let request = try JSONDecoder().decode(Request.self, from: Data(args.utf8)).request
            if request.query == "first" {
                first.fulfill()
                var iterator = release.stream.makeAsyncIterator()
                _ = await iterator.next()
                retired.fulfill()
            } else {
                newer.fulfill()
            }
            let key = request.query
            let result = SessionSearchResult(resultId: key, sessionKey: key, nativeId: key, title: key,
                                             matchKind: "metadata", positionKey: "session", snippet: key)
            return try JSONEncoder().encode(SessionSearchResponse(provider: .codex, scope: .provider, query: key,
                                                                  results: [result], truncated: false))
        }
        let store = RuntimeConnectionStore(transport: transport, defaults: UserDefaults(suiteName: UUID().uuidString)!)
        var selection: String?
        let host = NSHostingView(rootView: SessionSearchModalView(store: store, provider: .codex, currentSessionKey: nil,
                                                                  onSelectResult: { selection = $0.sessionKey }, onClose: {}))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 680, height: 480), styleMask: [.titled], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        func input(_ root: NSView) -> IMEGuardedNSTextField? {
            if let field = root as? IMEGuardedNSTextField { return field }
            return root.subviews.lazy.compactMap(input).first
        }
        let field = try XCTUnwrap(input(host))
        window.makeFirstResponder(field)
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        func enter(_ text: String) {
            field.stringValue = text
            field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
            host.layoutSubtreeIfNeeded()
        }
        enter("first")
        await fulfillment(of: [first], timeout: 3)
        enter("second")
        await fulfillment(of: [newer], timeout: 3)
        release.continuation.yield()
        await fulfillment(of: [retired], timeout: 3)
        for _ in 0 ..< 50 where selection == nil {
            host.layoutSubtreeIfNeeded()
            _ = field.delegate?.control?(field, textView: editor, doCommandBy: #selector(NSResponder.insertNewline(_:)))
            await Task.yield()
        }
        XCTAssertEqual(selection, "second")
    }

    /// While a new query runs the previous matches stay on screen but cannot be opened.
    @MainActor
    func testStaleResultsStayVisibleButCannotBeOpened() async throws {
        let blocked = expectation(description: "second query sent")
        let release = AsyncStream<Void>.makeStream()
        defer { release.continuation.finish() }
        let transport = MockRuntimeTransport { _, args in
            struct Request: Decodable { let request: SessionSearchRequest }
            let request = try JSONDecoder().decode(Request.self, from: Data(args.utf8)).request
            XCTAssertEqual(request.limit, 200, "All matches arrive in one page")
            if request.query == "second" {
                blocked.fulfill()
                var iterator = release.stream.makeAsyncIterator()
                _ = await iterator.next()
            }
            let results = (0 ..< 6).map {
                SessionSearchResult(resultId: "\(request.query)-\($0)", sessionKey: request.query, nativeId: "n\($0)", title: "Title \($0)",
                                    matchKind: "agent_message_chunk", positionKey: "p\($0)", snippet: "matched \(request.query)")
            }
            return try JSONEncoder().encode(SessionSearchResponse(provider: .codex, scope: .provider, query: request.query,
                                                                  results: results, truncated: false, warnings: ["仅搜索最近 200 个会话"]))
        }
        let store = RuntimeConnectionStore(transport: transport, defaults: UserDefaults(suiteName: UUID().uuidString)!)
        var selection: String?
        let host = NSHostingView(rootView: SessionSearchModalView(store: store, provider: .codex, currentSessionKey: nil,
                                                                  onSelectResult: { selection = $0.sessionKey }, onClose: {}))
        let size = NSSize(width: 720, height: 520)
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: size), styleMask: [.titled], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        func input(_ root: NSView) -> IMEGuardedNSTextField? {
            if let field = root as? IMEGuardedNSTextField { return field }
            return root.subviews.lazy.compactMap(input).first
        }
        let field = try XCTUnwrap(input(host))
        window.makeFirstResponder(field)
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        func enter(_ text: String) {
            field.stringValue = text
            field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
            host.layoutSubtreeIfNeeded()
        }
        func pressReturn() {
            host.layoutSubtreeIfNeeded()
            _ = field.delegate?.control?(field, textView: editor, doCommandBy: #selector(NSResponder.insertNewline(_:)))
        }
        let pngDir = ProcessInfo.processInfo.environment["AGENTHUB_SNAPSHOT_PNG_DIR"]
        func drawnResultPixels(_ name: String) throws -> Int {
            let pixels = try OffscreenRenderHelper.renderNSView(host, size: size, appearance: .aqua, bottomOriginRows: false,
                                                                pngPath: pngDir.map { "\($0)/search-\(name).png" })
            return OffscreenRenderHelper.countNonBackgroundPixels(pixels, imageWidth: 720, region: (60, 200, 500, 200), bg: (255, 255, 255), threshold: 60)
        }

        enter("first")
        try await Task.sleep(nanoseconds: 400_000_000)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(try drawnResultPixels("results"), 500)

        enter("second")
        await fulfillment(of: [blocked], timeout: 3)
        XCTAssertGreaterThan(try drawnResultPixels("stale"), 100, "Typing must not blank the previous matches")
        pressReturn()
        XCTAssertNil(selection, "Return must not open a match of another query")

        release.continuation.yield()
        for _ in 0 ..< 100 where selection == nil {
            pressReturn()
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertEqual(selection, "second")
        XCTAssertEqual(SessionSearchMatchKind.label(for: "agent_message_chunk"), "助手回复")
        XCTAssertEqual(SessionSearchMatchKind.label(for: "some_native_kind"), "内容", "Native kinds are never shown raw")
    }
}
