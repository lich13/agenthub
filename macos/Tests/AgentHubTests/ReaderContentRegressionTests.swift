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
        view.subviews.flatMap { ($0 as? T).map { [$0] } ?? [] + descendants(of: $0, as: type) }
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

    private func stage(_ view: NSView, scheme: ColorSchemeKind) -> NSView {
        let stage = FlippedDocumentView(frame: NSRect(origin: .zero, size: view.frame.size))
        stage.wantsLayer = true
        stage.layer?.backgroundColor = DesignPalette.resolve(scheme: scheme, workspace: .codex).background.nsColor.cgColor
        stage.addSubview(view)
        return stage
    }
}
