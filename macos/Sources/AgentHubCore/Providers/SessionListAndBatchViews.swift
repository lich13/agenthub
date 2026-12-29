import AppKit
import SwiftUI

// MARK: - Provider Menu Action Builder (Exact 7-Platform Matrix from §2.3)

enum ProviderMenuMatrixBuilder {
    static func buildActions(
        provider: SessionProvider,
        isHeaderMenu: Bool,
        isLocalMachine: Bool,
        id: String,
        path: String,
        cwd: String,
        archived: Bool,
        canRename: Bool,
        renameBlockReason: String? = nil,
        canArchive: Bool,
        archiveBlockReason: String? = nil,
        canDelete: Bool,
        deleteBlockReason: String? = nil,
        busy: Bool,
        latestReplyText: String?,
        onRename: (() -> Void)?,
        onToggleArchive: (() -> Void)?,
        onCopy: @escaping (String, String) -> Void,
        onRevealInFinder: @escaping (String) -> Void,
        onDelete: (() -> Void)?
    ) -> [SessionMenuAction] {
        var list: [SessionMenuAction] = []
        let resolvedRenameReason: String? = !canRename
            ? (renameBlockReason ?? (archived ? "已归档线程不可改名" : "当前线程不可改名"))
            : nil
        let revealReason: String? = !isLocalMachine
            ? "仅可在本机 Finder 中显示本机会话"
            : (path.isEmpty ? "当前会话暂无本地文件路径" : nil)

        func appendHeaderCopyReplyIfNeeded() {
            guard isHeaderMenu else { return }
            if let reply = latestReplyText, !reply.isEmpty {
                list.append(SessionMenuAction(
                    id: "copy-reply",
                    label: "复制答复",
                    icon: .copy,
                    run: { onCopy(reply, "已复制答复") }
                ))
            } else {
                list.append(SessionMenuAction(
                    id: "copy-reply",
                    label: "复制答复",
                    icon: .copy,
                    disabled: true,
                    reason: "当前会话暂无可复制的助手答复",
                    run: {}
                ))
            }
        }

        switch provider {
        case .codex:
            if let onRename {
                list.append(SessionMenuAction(
                    id: "rename",
                    label: "改名",
                    icon: .pencil,
                    disabled: !canRename || busy,
                    reason: resolvedRenameReason,
                    run: onRename
                ))
            }
            if let onToggleArchive {
                let archiveLabel = archived ? (isHeaderMenu ? "取消归档" : "恢复") : "归档"
                list.append(SessionMenuAction(
                    id: archived ? "restore" : "archive",
                    label: archiveLabel,
                    icon: archived ? .archiveRestore : .archive,
                    disabled: !canArchive || busy,
                    reason: !canArchive ? archiveBlockReason : nil,
                    run: onToggleArchive
                ))
            }
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制 ID", icon: .copy, run: { onCopy(id, "已复制") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制") }))
            if let cmd = HistoryAndResumeHelpers.threadResumeCommand(id) {
                list.append(SessionMenuAction(id: "copy-resume", label: "复制恢复命令", icon: .copy, run: { onCopy(cmd, "已复制") }))
            }
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
            if let onDelete {
                list.append(SessionMenuAction(
                    id: "delete",
                    label: "永久删除",
                    icon: .trash2,
                    danger: true,
                    disabled: !canDelete || busy,
                    reason: !canDelete ? deleteBlockReason : nil,
                    run: onDelete
                ))
            }

        case .claudeCode:
            if let onRename {
                list.append(SessionMenuAction(
                    id: "rename",
                    label: "改名",
                    icon: .pencil,
                    disabled: !canRename || busy,
                    reason: resolvedRenameReason,
                    run: onRename
                ))
            }
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制线程 ID", icon: .copy, run: { onCopy(id, "已复制") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制文件路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制") }))
            let cmd = HistoryAndResumeHelpers.claudeResumeCommand(cwd: cwd, id: id)
            list.append(SessionMenuAction(id: "copy-resume", label: "复制恢复命令", icon: .terminal, run: { onCopy(cmd, "已复制") }))
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
            if let onDelete {
                list.append(SessionMenuAction(
                    id: "delete",
                    label: "删除任务文件",
                    icon: .trash2,
                    danger: true,
                    disabled: !canDelete || busy,
                    run: onDelete
                ))
            }

        case .grok:
            if let onRename {
                list.append(SessionMenuAction(
                    id: "rename",
                    label: "改名",
                    icon: .pencil,
                    disabled: !canRename || busy,
                    reason: resolvedRenameReason,
                    run: onRename
                ))
            }
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制线程 ID", icon: .copy, run: { onCopy(id, "已复制线程 ID") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制路径") }))
            let cmd = HistoryAndResumeHelpers.grokResumeCommand(cwd: cwd, id: id)
            list.append(SessionMenuAction(id: "copy-resume", label: "复制恢复命令", icon: .terminal, run: { onCopy(cmd, "已复制恢复命令") }))
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
            if let onDelete {
                list.append(SessionMenuAction(
                    id: "delete",
                    label: "删除任务文件",
                    icon: .trash2,
                    danger: true,
                    disabled: !canDelete || busy,
                    run: onDelete
                ))
            }

        case .antigravity, .dsh:
            if let onRename {
                list.append(SessionMenuAction(
                    id: "rename",
                    label: "改名",
                    icon: .pencil,
                    disabled: !canRename || busy,
                    reason: resolvedRenameReason,
                    run: onRename
                ))
            }
            if let onToggleArchive {
                let archiveLabel = archived ? (isHeaderMenu ? "取消归档" : "恢复") : "归档"
                list.append(SessionMenuAction(
                    id: archived ? "restore" : "archive",
                    label: archiveLabel,
                    icon: archived ? .archiveRestore : .archive,
                    disabled: !canArchive || busy,
                    reason: !canArchive ? archiveBlockReason : nil,
                    run: onToggleArchive
                ))
            }
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制 ID", icon: .copy, run: { onCopy(id, "已复制 ID") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制路径") }))
            // Antigravity & DSH explicitly omit 复制恢复命令
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
            if let onDelete {
                list.append(SessionMenuAction(
                    id: "delete",
                    label: "永久删除",
                    icon: .trash2,
                    danger: true,
                    disabled: !canDelete || busy,
                    reason: !canDelete ? deleteBlockReason : nil,
                    run: onDelete
                ))
            }

        case .pi:
            // Pi has no archive; rename, resume command and delete only
            if let onRename {
                list.append(SessionMenuAction(
                    id: "rename",
                    label: "改名",
                    icon: .pencil,
                    disabled: !canRename || busy,
                    reason: resolvedRenameReason,
                    run: onRename
                ))
            }
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制 ID", icon: .copy, run: { onCopy(id, "已复制 ID") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制路径") }))
            let cmd = HistoryAndResumeHelpers.piResumeCommand(cwd: cwd, id: id)
            list.append(SessionMenuAction(id: "copy-resume", label: "复制恢复命令", icon: .terminal, run: { onCopy(cmd, "已复制恢复命令") }))
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
            if let onDelete {
                list.append(SessionMenuAction(
                    id: "delete",
                    label: "永久删除",
                    icon: .trash2,
                    danger: true,
                    disabled: !canDelete || busy,
                    reason: !canDelete ? deleteBlockReason : nil,
                    run: onDelete
                ))
            }

        case .grokbot:
            appendHeaderCopyReplyIfNeeded()
            list.append(SessionMenuAction(id: "copy-id", label: "复制 ID", icon: .copy, run: { onCopy(id, "已复制 ID") }))
            list.append(SessionMenuAction(id: "copy-path", label: "复制路径", icon: .copy, disabled: path.isEmpty, run: { onCopy(path, "已复制路径") }))
            list.append(SessionMenuAction(
                id: "reveal",
                label: "在 Finder 中显示",
                icon: .folderOpen,
                disabled: !isLocalMachine || path.isEmpty,
                reason: revealReason,
                run: { onRevealInFinder(path) }
            ))
        }

        return list
    }

    static func buildBatchContextMenuActions(
        selectedCount: Int,
        operations: [SessionOperation],
        busy: Bool,
        onPrepare: @escaping (SessionOperation) -> Void,
        onClear: @escaping () -> Void
    ) -> [SessionMenuAction] {
        guard selectedCount >= 2 else { return [] }
        var actions: [SessionMenuAction] = operations.map { op in
            let label = (op == .delete)
                ? "删除所选 \(selectedCount) 项…"
                : "\(op.label)所选 \(selectedCount) 项"
            let icon: LucideIconName = switch op {
            case .delete: .trash2
            case .restore: .archiveRestore
            case .archive: .archive
            }
            return SessionMenuAction(
                id: "batch-\(op.rawValue)",
                label: label,
                icon: icon,
                danger: op == .delete,
                disabled: busy,
                run: { onPrepare(op) }
            )
        }
        actions.append(SessionMenuAction(
            id: "batch-clear",
            label: "取消选择",
            icon: .x,
            disabled: busy,
            run: onClear
        ))
        return actions
    }

    static func shouldTriggerBatchDeleteKey(
        keyCode: UInt16,
        charactersIgnoringModifiers: String?,
        modifierFlags: NSEvent.ModifierFlags
    ) -> Bool {
        let cmdPressed = modifierFlags.contains(.command)
        // Forward Delete is keyCode 117 or Unicode \u{F728}; Backspace is keyCode 51 (\u{7F})
        if keyCode == 117 || charactersIgnoringModifiers == "\u{F728}" {
            return true
        }
        if (keyCode == 51 || charactersIgnoringModifiers == "\u{7F}") && cmdPressed {
            return true
        }
        return false
    }

    static func shouldTriggerRenameKey(
        keyCode: UInt16,
        charactersIgnoringModifiers: String?,
        modifierFlags: NSEvent.ModifierFlags
    ) -> Bool {
        let disallowed: NSEvent.ModifierFlags = [.command, .control, .option]
        guard modifierFlags.intersection(disallowed).isEmpty else { return false }
        return keyCode == 120 || charactersIgnoringModifiers == "\u{F705}"
    }

    /// Shift+F10, or the dedicated menu key of external keyboards.
    static func shouldTriggerMenuKey(keyCode: UInt16, modifierFlags: NSEvent.ModifierFlags) -> Bool {
        let pressed = modifierFlags.intersection([.command, .control, .option, .shift])
        return (keyCode == 109 && pressed == .shift) || (keyCode == 110 && pressed.isEmpty)
    }
}

struct WorkspaceKeyboardShortcutMonitorView: NSViewRepresentable {
    var isModalOpen: Bool
    var onRenameSelected: () -> Bool
    var onEscapeClearSelection: () -> Bool
    var onBatchDelete: () -> Bool
    /// The row the keyboard currently addresses and the actions a right click there would offer.
    var menuTarget: () -> (rowKey: String, actions: [SessionMenuAction])?

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        context.coordinator.attach(to: view)
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.parent = self
        context.coordinator.attach(to: nsView)
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.detach()
    }

    @MainActor
    final class Coordinator {
        var parent: WorkspaceKeyboardShortcutMonitorView
        private weak var hostView: NSView?
        private var monitor: Any?

        init(parent: WorkspaceKeyboardShortcutMonitorView) {
            self.parent = parent
        }

        func attach(to view: NSView) {
            hostView = view
            guard monitor == nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self else { return event }
                return self.handleKeyDown(event) ? nil : event
            }
        }

        func detach() {
            if let monitor {
                NSEvent.removeMonitor(monitor)
                self.monitor = nil
            }
        }

        private func handleKeyDown(_ event: NSEvent) -> Bool {
            guard !parent.isModalOpen,
                  !ModalPresentationRegistry.shared.hasActiveModal,
                  let win = hostView?.window,
                  event.window === win,
                  win.attachedSheet == nil,
                  NSApp.modalWindow == nil
            else { return false }

            if let tv = win.firstResponder as? NSTextView, tv.isEditable {
                return false
            }

            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if ProviderMenuMatrixBuilder.shouldTriggerRenameKey(
                keyCode: event.keyCode,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers,
                modifierFlags: flags
            ) {
                return parent.onRenameSelected()
            }
            if event.keyCode == 53 && flags.isEmpty {
                return parent.onEscapeClearSelection()
            }
            if ProviderMenuMatrixBuilder.shouldTriggerBatchDeleteKey(
                keyCode: event.keyCode,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers,
                modifierFlags: flags
            ) {
                return parent.onBatchDelete()
            }
            if ProviderMenuMatrixBuilder.shouldTriggerMenuKey(keyCode: event.keyCode, modifierFlags: flags) {
                guard let target = parent.menuTarget(), !target.actions.isEmpty else { return false }
                // A row scrolled out of the lazy list has no view; the menu then opens at the page centre.
                let row = win.contentView.flatMap { SessionRowMenuNSView.find(rowKey: target.rowKey, in: $0) }
                if let anchor = row ?? hostView { NativeMenu.popUp(target.actions, below: anchor) }
                return true
            }
            return false
        }
    }
}

// MARK: - Session Storage Badge & Renameable Session Row

struct SessionStorageBadgeView: View {
    @Environment(\.agentHubPalette) private var palette
    let size: SessionStorageSize?

    init(size: SessionStorageSize?) {
        self.size = size
    }

    static func resolvedColor(forTone tone: String, palette: DesignPalette) -> RGBAColor {
        switch tone {
        case "danger": return palette.errFg
        case "warning": return palette.warnFg
        case "success": return palette.okFg
        default: return palette.textMuted
        }
    }

    static func resolvedColor(for size: SessionStorageSize?, palette: DesignPalette) -> RGBAColor {
        resolvedColor(forTone: SessionStorageFormatter.format(size).tone, palette: palette)
    }

    var body: some View {
        let formatted = SessionStorageFormatter.format(size)
        let fg = Self.resolvedColor(forTone: formatted.tone, palette: palette)
        Text(formatted.label)
            .font(DesignFonts.body(11, weight: .medium))
            .foregroundStyle(fg.color)
            .multilineTextAlignment(.trailing)
            .lineLimit(1)
            .frame(minWidth: 42, alignment: .trailing)
            .fixedSize(horizontal: true, vertical: false)
            .help(formatted.title)
    }
}

struct DeletePathCodeBlockView: View {
    @Environment(\.agentHubPalette) private var palette
    let path: String

    init(_ path: String) {
        self.path = path
    }

    var body: some View {
        Text(path)
            .font(DesignFonts.mono(12))
            .foregroundStyle(palette.textPrimary.color)
            .textSelection(.enabled)
            .padding(.vertical, 10)
            .padding(.horizontal, 12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(palette.codeBg.color)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(palette.borderSubtle.color, lineWidth: 1)
            )
    }
}

// MARK: - Row Context Menu

/// Transparent layer that gives a sidebar row its context menu. It belongs to the row, so a right click
/// acts on the row under the pointer rather than on the session open in the reader.
struct SessionRowMenuArea: NSViewRepresentable {
    let rowKey: String
    let actions: () -> [SessionMenuAction]

    func makeNSView(context: Context) -> SessionRowMenuNSView {
        let view = SessionRowMenuNSView()
        updateNSView(view, context: context)
        return view
    }

    func updateNSView(_ nsView: SessionRowMenuNSView, context: Context) {
        nsView.rowKey = rowKey
        nsView.actions = actions
    }
}

final class SessionRowMenuNSView: NSView {
    fileprivate(set) var rowKey = ""
    fileprivate var actions: () -> [SessionMenuAction] = { [] }

    static func find(rowKey: String, in root: NSView) -> SessionRowMenuNSView? {
        if let row = root as? SessionRowMenuNSView, row.rowKey == rowKey { return row }
        for child in root.subviews {
            if let hit = find(rowKey: rowKey, in: child) { return hit }
        }
        return nil
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        // `point` is in the superview's coordinates.
        guard frame.contains(point), let event = NSApp.currentEvent else { return nil }
        switch event.type {
        case .rightMouseDown, .rightMouseUp: return self
        case .leftMouseDown, .leftMouseUp: return event.modifierFlags.contains(.control) ? self : nil
        default: return nil
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let current = actions()
        return current.isEmpty ? nil : NativeMenu.build(current)
    }

    override func mouseDown(with event: NSEvent) {
        guard event.modifierFlags.contains(.control) else { return super.mouseDown(with: event) }
        if let menu = menu(for: event) { NSMenu.popUpContextMenu(menu, with: event, for: self) }
    }
}

struct RenameableSessionRowView: View {
    @Environment(\.agentHubPalette) private var palette
    let sessionKey: String
    var leadingBrandIcon: AgentBrandId? = nil
    let title: String
    var idLine: String? = nil
    let subtitle: String
    var inlinePreview: String = ""
    var isCodexCompactRow: Bool = false
    let statusText: String
    let running: Bool
    let storageSize: SessionStorageSize?
    let selected: Bool
    let selecting: Bool
    let multiSelected: Bool
    let disabled: Bool
    let canRename: Bool
    let renameBlockReason: String?
    var externalRenameRequestId: Int = 0
    var batchSelectedCount: Int = 0
    let rowMenuActions: () -> [SessionMenuAction]
    let batchMenuActions: () -> [SessionMenuAction]
    let onRowClick: (SessionClick) -> Void
    let onRename: ((String) async throws -> Void)?

    init(
        sessionKey: String,
        leadingBrandIcon: AgentBrandId? = nil,
        title: String,
        idLine: String? = nil,
        subtitle: String,
        inlinePreview: String = "",
        isCodexCompactRow: Bool = false,
        statusText: String,
        running: Bool,
        storageSize: SessionStorageSize?,
        selected: Bool,
        selecting: Bool,
        multiSelected: Bool,
        disabled: Bool,
        canRename: Bool,
        renameBlockReason: String?,
        externalRenameRequestId: Int = 0,
        batchSelectedCount: Int = 0,
        rowMenuActions: @autoclosure @escaping () -> [SessionMenuAction],
        batchMenuActions: @autoclosure @escaping () -> [SessionMenuAction],
        onRowClick: @escaping (SessionClick) -> Void,
        onRename: ((String) async throws -> Void)?
    ) {
        self.sessionKey = sessionKey
        self.leadingBrandIcon = leadingBrandIcon
        self.title = title
        self.idLine = idLine
        self.subtitle = subtitle
        self.inlinePreview = inlinePreview
        self.isCodexCompactRow = isCodexCompactRow
        self.statusText = statusText
        self.running = running
        self.storageSize = storageSize
        self.selected = selected
        self.selecting = selecting
        self.multiSelected = multiSelected
        self.disabled = disabled
        self.canRename = canRename
        self.renameBlockReason = renameBlockReason
        self.externalRenameRequestId = externalRenameRequestId
        self.batchSelectedCount = batchSelectedCount
        self.rowMenuActions = rowMenuActions
        self.batchMenuActions = batchMenuActions
        self.onRowClick = onRowClick
        self.onRename = onRename
    }

    @State private var editing: Bool = false
    @State private var draft: String = ""
    @State private var saving: Bool = false
    @State private var errorText: String?
    @State private var failedDraft: String?
    @State private var isRowHovered: Bool = false

    /// While selecting, only a multi-selected row offers a menu, and it acts on the whole selection.
    private func contextMenuActions() -> [SessionMenuAction] {
        if disabled { return [] }
        if multiSelected && batchSelectedCount >= 2 { return batchMenuActions() }
        return selecting ? [] : rowMenuActions()
    }

    var body: some View {
        let hidesEllipsis = selecting || multiSelected

        VStack(alignment: .leading, spacing: 4) {
            if editing {
                VStack(alignment: .leading, spacing: 4) {
                    IMEGuardedInlineTextField(
                        text: $draft,
                        maxLength: 200,
                        placeholder: "线程名称",
                        autoFocus: true,
                        onSubmit: { Task { await saveRename(restoreFocus: true) } },
                        onCancel: {
                            editing = false
                            errorText = nil
                        },
                        onBlur: { Task { await saveRename(restoreFocus: false) } }
                    )
                    .frame(height: 30)
                    .padding(.horizontal, 10)
                    .background(RoundedRectangle(cornerRadius: 8).fill(palette.background.color))
                    .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.borderStrong.color, lineWidth: 1))

                    Text(saving ? "正在保存…" : "Enter 保存 · Esc 取消")
                        .font(DesignFonts.body(10))
                        .foregroundStyle(palette.textMuted.color)
                }
                .padding(.vertical, 8)
                .padding(.horizontal, 10)
                .background(RoundedRectangle(cornerRadius: 10).fill(palette.elevated.color))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(palette.accentBorder.color, lineWidth: 1))
            } else {
                ZStack(alignment: .topTrailing) {
                    Button {
                        let currentEvent = NSApp.currentEvent
                        let flags = currentEvent?.modifierFlags ?? []
                        let click = SessionClick(
                            detail: max(1, currentEvent?.clickCount ?? 1),
                            metaKey: flags.contains(.command),
                            shiftKey: flags.contains(.shift),
                            ctrlKey: flags.contains(.control)
                        )
                        if click.ctrlKey {
                            return
                        } else if !selecting && click.detail >= 2 && !click.metaKey && !click.shiftKey {
                            beginRename()
                        } else {
                            onRowClick(click)
                        }
                    } label: {
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(alignment: .firstTextBaseline, spacing: 6) {
                                if let leadingBrandIcon {
                                    AgentBrandIcon(leadingBrandIcon, size: 14)
                                        .foregroundStyle(palette.textSecondary.color)
                                        .frame(width: 14, height: 14)
                                        .alignmentGuide(.firstTextBaseline) { d in d[.bottom] - 2 }
                                }
                                Text(title)
                                    .font(DesignFonts.body(13, weight: .medium))
                                    .foregroundStyle(palette.textPrimary.color)
                                    .lineSpacing(2.6)
                                    .lineLimit(2)
                                    .multilineTextAlignment(.leading)
                            }

                            if isCodexCompactRow {
                                if !subtitle.isEmpty {
                                    Text(subtitle)
                                        .font(DesignFonts.body(11.5))
                                        .kerning(-0.001)
                                        .foregroundStyle(palette.textMuted.color)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                }
                                HStack(spacing: 6) {
                                    if running {
                                        RunningIndicator(size: 13)
                                    } else {
                                        Text(statusText)
                                            .font(DesignFonts.body(11.5))
                                            .foregroundStyle(palette.textMuted.color)
                                            .lineLimit(1)
                                            .fixedSize(horizontal: true, vertical: false)
                                    }
                                    if !inlinePreview.isEmpty {
                                        Text(inlinePreview)
                                            .font(DesignFonts.body(11.5))
                                            .foregroundStyle(palette.textMuted.color)
                                            .lineLimit(1)
                                    }
                                    Spacer(minLength: 4)
                                    SessionStorageBadgeView(size: storageSize)
                                }
                            } else {
                                if let idLine, !idLine.isEmpty {
                                    Text(idLine)
                                        .font(DesignFonts.mono(11))
                                        .foregroundStyle(palette.textMuted.color)
                                        .lineLimit(1)
                                }
                                if !subtitle.isEmpty {
                                    Text(subtitle)
                                        .font(DesignFonts.body(11.5))
                                        .kerning(-0.001)
                                        .foregroundStyle(palette.textMuted.color)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                }
                                HStack(spacing: 6) {
                                    if running {
                                        RunningIndicator(size: 13)
                                    } else {
                                        Text(statusText)
                                            .font(DesignFonts.body(11.5))
                                            .foregroundStyle(palette.textMuted.color)
                                            .lineLimit(1)
                                            .fixedSize(horizontal: true, vertical: false)
                                    }
                                    Spacer(minLength: 4)
                                    SessionStorageBadgeView(size: storageSize)
                                }
                            }
                        }
                        .padding(.vertical, 9)
                        .padding(.leading, 11)
                        .padding(.trailing, hidesEllipsis ? 11 : 34)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(FullWidthRowButtonStyle(
                        selected: selected && !multiSelected,
                        multiSelected: multiSelected,
                        cornerRadius: 10
                    ))
                    .disabled(disabled)
                    .overlay(SessionRowMenuArea(rowKey: sessionKey, actions: contextMenuActions))

                    if !hidesEllipsis && !disabled {
                        AnchoredMenuButton(accessibilityLabel: "线程操作", actions: rowMenuActions) {
                            LucideIcon(.moreHorizontal, size: 17)
                                .foregroundStyle(palette.textMuted.color)
                                .frame(width: 28, height: 28)
                                .background(
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .fill(palette.hover.color.opacity(isRowHovered ? 0.65 : 0))
                                )
                                .contentShape(Rectangle())
                        }
                        .padding(.top, 8)
                        .padding(.trailing, 6)
                        .opacity(isRowHovered ? 1.0 : 0.0)
                        .allowsHitTesting(isRowHovered)
                    }
                }
                .onHover { hovered in
                    if isRowHovered != hovered { isRowHovered = hovered }
                }
            }

            if let errorText {
                Text(errorText)
                    .font(DesignFonts.body(11))
                    .foregroundStyle(palette.errFg.color)
                    .padding(.vertical, 4)
                    .padding(.horizontal, 10)
            }
        }
        .onChange(of: selecting) { isSel in
            if isSel {
                editing = false
                errorText = nil
            }
        }
        .onChange(of: multiSelected) { isMulti in
            if isMulti { editing = false; errorText = nil }
        }
        .onChange(of: externalRenameRequestId) { reqId in
            if reqId > 0 {
                beginRename()
            }
        }
    }

    func beginRename() {
        guard onRename != nil, !disabled, !selecting, !multiSelected else { return }
        if !canRename {
            errorText = renameBlockReason ?? "当前线程不可改名"
            return
        }
        failedDraft = nil
        errorText = nil
        draft = title
        editing = true
    }

    private func saveRename(restoreFocus: Bool) async {
        guard let onRename, editing, !saving else { return }
        let next = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !next.isEmpty else {
            errorText = "名称不能为空"
            return
        }
        if next == title {
            editing = false
            errorText = nil
            return
        }
        // Blur must NOT replay a write that already failed for this exact draft!
        if !restoreFocus && next == failedDraft {
            editing = false
            errorText = nil
            return
        }
        saving = true
        errorText = nil
        defer { saving = false }
        do {
            try await onRename(next)
            editing = false
        } catch {
            failedDraft = next
            errorText = error.localizedDescription
        }
    }
}

// MARK: - Frameless Collapsible Project Workspace Group Header

struct ProjectWorkspaceGroupHeaderView: View {
    @Environment(\.agentHubPalette) private var palette
    let displayName: String
    let fullPath: String?
    let count: Int
    let status: ProjectWorkspaceAggregateStatus
    let expanded: Bool
    let isFilteredToThisGroup: Bool
    let onToggleExpanded: () -> Void
    var onFilterOnlyThisGroup: (() -> Void)? = nil
    var onSelectAllInGroup: (() -> Void)? = nil
    var onCopyPath: ((String) -> Void)? = nil

    @State private var hovered: Bool = false

    init(
        displayName: String,
        fullPath: String?,
        count: Int,
        status: ProjectWorkspaceAggregateStatus,
        expanded: Bool,
        isFilteredToThisGroup: Bool = false,
        onToggleExpanded: @escaping () -> Void,
        onFilterOnlyThisGroup: (() -> Void)? = nil,
        onSelectAllInGroup: (() -> Void)? = nil,
        onCopyPath: ((String) -> Void)? = nil
    ) {
        self.displayName = displayName
        self.fullPath = fullPath
        self.count = count
        self.status = status
        self.expanded = expanded
        self.isFilteredToThisGroup = isFilteredToThisGroup
        self.onToggleExpanded = onToggleExpanded
        self.onFilterOnlyThisGroup = onFilterOnlyThisGroup
        self.onSelectAllInGroup = onSelectAllInGroup
        self.onCopyPath = onCopyPath
    }

    var body: some View {
        Button(action: onToggleExpanded) {
            HStack(spacing: 6) {
                LucideIcon(expanded ? .chevronDown : .chevronRight, size: 13)
                    .foregroundStyle((expanded ? palette.textSecondary : palette.textMuted).color)

                LucideIcon(.folderGit2, size: 13)
                    .foregroundStyle((isFilteredToThisGroup ? palette.accent : palette.textMuted).color)

                Text(displayName)
                    .font(DesignFonts.body(12, weight: .semibold))
                    .kerning(-0.001)
                    .foregroundStyle(palette.textSecondary.color)
                    .lineLimit(1)
                    .truncationMode(.middle)

                Spacer(minLength: 4)

                statusIndicator

                Text("\(count)")
                    .font(DesignFonts.body(11, weight: .medium))
                    .foregroundStyle(palette.textMuted.color)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(palette.elevated.color))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .frame(minHeight: 28)
            .background(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(hovered ? palette.hover.color.opacity(0.65) : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainHitButtonStyle())
        .onHover { hovered = $0 }
        .help(fullPath ?? displayName)
        .accessibilityLabel("\(displayName)，\(count) 个会话")
        .overlay(SessionRowMenuArea(rowKey: fullPath ?? displayName, actions: buildContextActions))
    }

    @ViewBuilder
    private var statusIndicator: some View {
        switch status {
        case .attention:
            Circle()
                .fill(palette.warnFg.color)
                .frame(width: 7, height: 7)
                .accessibilityLabel("待处理")
        case .running:
            RunningIndicator(size: 11)
        case .failed:
            Circle()
                .fill(palette.errFg.color)
                .frame(width: 7, height: 7)
                .accessibilityLabel("异常")
        case .idle:
            EmptyView()
        }
    }

    private func buildContextActions() -> [SessionMenuAction] {
        var actions: [SessionMenuAction] = []
        if let onFilterOnlyThisGroup {
            actions.append(SessionMenuAction(
                id: "filter-workspace",
                label: isFilteredToThisGroup ? "显示全部工作区" : "仅看此工作区",
                icon: isFilteredToThisGroup ? .x : .slidersHorizontal,
                run: onFilterOnlyThisGroup
            ))
        }
        if let onSelectAllInGroup, expanded, count > 0 {
            actions.append(SessionMenuAction(
                id: "select-workspace-all",
                label: "全选此工作区可见会话",
                icon: .checkCircle2,
                run: onSelectAllInGroup
            ))
        }
        if let onCopyPath, let fullPath, !fullPath.isEmpty {
            actions.append(SessionMenuAction(
                id: "copy-workspace-path",
                label: "复制工作区路径",
                icon: .copy,
                run: { onCopyPath(fullPath) }
            ))
        }
        return actions
    }
}

// MARK: - Bottom Session Batch Controls & Backdrop-Safe ConfirmDialog

struct SessionBatchBarAndDialogView: View {
    @Environment(\.agentHubPalette) private var palette
    let selectedCount: Int
    let operations: [SessionOperation]
    let busy: Bool
    let notice: String?
    var prepareError: String? = nil
    var executeError: String? = nil
    let result: SessionBatchResult?
    let onSelectAll: () -> Void
    let onClear: () -> Void
    let onPrepareOperation: (SessionOperation) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if selectedCount > 0 {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("已选 \(selectedCount)")
                            .font(DesignFonts.body(12, weight: .semibold))
                            .foregroundStyle(palette.textPrimary.color)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Capsule().fill(palette.selected.color))

                        Button(action: onSelectAll) {
                            Text("全选")
                                .font(DesignFonts.body(12, weight: .semibold))
                                .foregroundStyle(palette.accent.color)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 3)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(PlainHitButtonStyle())
                        .disabled(busy)

                        Spacer()

                        Button(action: onClear) {
                            LucideIcon(.x, size: 15)
                        }
                        .buttonStyle(IconButtonStyle(dimension: 26))
                        .disabled(busy)
                        .accessibilityLabel("取消多选")
                    }

                    FlowButtonRow(spacing: 6, lineSpacing: 6) {
                        ForEach(operations, id: \.rawValue) { op in
                            if op == .delete {
                                Button("\(op.label)所选线程") {
                                    onPrepareOperation(op)
                                }
                                .buttonStyle(DangerButtonStyle())
                                .disabled(busy)
                            } else {
                                Button("\(op.label)所选线程") {
                                    onPrepareOperation(op)
                                }
                                .buttonStyle(SecondaryButtonStyle())
                                .disabled(busy)
                            }
                        }
                    }
                }
                .padding(10)
                .background(RoundedRectangle(cornerRadius: 12).fill(palette.elevated.color))
                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(palette.borderStrong.color, lineWidth: 1))
            }

            if let notice, !notice.isEmpty {
                Text(notice)
                    .font(DesignFonts.body(12))
                    .foregroundStyle(palette.errFg.color)
            }

            if let prepareError, !prepareError.isEmpty {
                Text(prepareError)
                    .font(DesignFonts.body(12))
                    .foregroundStyle(palette.errFg.color)
            }

            if let executeError, !executeError.isEmpty {
                Text("\(executeError)。请刷新并重新预览。")
                    .font(DesignFonts.body(12))
                    .foregroundStyle(palette.errFg.color)
            }

            if let result {
                let okCount = result.items.filter { $0.status == "succeeded" }.count
                let failedItems = result.items.filter { $0.status != "succeeded" }
                VStack(alignment: .leading, spacing: 6) {
                    Text("已完成 \(okCount) 项，未完成 \(failedItems.count) 项")
                        .font(DesignFonts.body(12, weight: .medium))
                        .foregroundStyle(palette.textPrimary.color)

                    if !failedItems.isEmpty {
                        ScrollView(.vertical) {
                            VStack(alignment: .leading, spacing: 6) {
                                ForEach(Array(failedItems.enumerated()), id: \.offset) { _, item in
                                    VStack(alignment: .leading, spacing: 4) {
                                        Text("\(item.sessionKey)：\(item.message ?? "操作失败")")
                                            .font(DesignFonts.body(12))
                                            .foregroundStyle(palette.errFg.color)
                                        if let deletedIds = item.deletedIds, !deletedIds.isEmpty {
                                            Text("已删除 \(deletedIds.count) 个线程")
                                                .font(DesignFonts.body(11))
                                                .foregroundStyle(palette.errFg.color)
                                        }
                                        ForEach(item.residuals ?? [], id: \.self) { residual in
                                            DeletePathCodeBlockView(residual)
                                        }
                                    }
                                }
                            }
                        }
                        .frame(maxHeight: 160)
                    }
                }
            }
        }
    }
}

// MARK: - Shared Workspace Sidebar Controls & Filter Menu Builder

enum WorkspaceFilterMenuBuilder {
    static func buildActions<Item>(
        currentFilter: ProjectWorkspaceFilter,
        groups: [ProjectWorkspaceGroup<Item>],
        idPrefix: String = "ws-filter",
        onSelect: @escaping (ProjectWorkspaceFilter) -> Void
    ) -> [SessionMenuAction] {
        var actions = [
            SessionMenuAction(
                id: "\(idPrefix)-all",
                label: "全部工作区",
                selected: currentFilter == .all,
                run: { onSelect(.all) }
            ),
        ]
        for (index, group) in groups.enumerated() {
            actions.append(SessionMenuAction(
                id: "\(idPrefix)-\(group.id)",
                label: "\(group.displayName) (\(group.items.count))",
                selected: currentFilter.selectedKey == group.key,
                startsSection: index == 0,
                reason: group.fullPath,
                run: {
                    let keepSub = currentFilter.includeSubdirectories && group.key.path != nil
                    onSelect(.workspace(group.key, includeSubdirectories: keepSub))
                }
            ))
        }
        if case let .workspace(selectedKey, includeSub) = currentFilter, selectedKey.path != nil {
            actions.append(SessionMenuAction(
                id: "\(idPrefix)-sub-toggle",
                label: "包含子目录",
                selected: includeSub,
                startsSection: true,
                run: { onSelect(.workspace(selectedKey, includeSubdirectories: !includeSub)) }
            ))
        }
        return actions
    }
}

struct WorkspaceSidebarFilterMenuButton: View {
    @Environment(\.agentHubPalette) private var palette
    let isFiltered: Bool
    let makeActions: () -> [SessionMenuAction]

    init(isFiltered: Bool, makeActions: @escaping () -> [SessionMenuAction]) {
        self.isFiltered = isFiltered
        self.makeActions = makeActions
    }

    var body: some View {
        AnchoredMenuButton(alignRight: true, accessibilityLabel: "筛选工作区", actions: makeActions) {
            LucideIcon(.slidersHorizontal, size: 14)
                .foregroundStyle((isFiltered ? palette.accent : palette.textMuted).color)
                .frame(width: 25, height: 25)
                .background(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(isFiltered ? palette.accentSoft.color : Color.clear)
                )
                .contentShape(Rectangle())
        }
        .frame(width: 25, height: 25)
        .help("按工作区筛选")
    }
}

struct WorkspaceSidebarSearchField: View {
    @Environment(\.agentHubPalette) private var palette
    let placeholder: String
    @Binding var query: String
    @State private var draftQuery: String
    @State private var debounceTask: Task<Void, Never>?

    init(placeholder: String, query: Binding<String>) {
        self.placeholder = placeholder
        self._query = query
        self._draftQuery = State(initialValue: query.wrappedValue)
    }

    var body: some View {
        HStack(spacing: 8) {
            LucideIcon(.search, size: 15)
                .foregroundStyle(palette.textMuted.color)
            IMEGuardedInlineTextField(
                text: $draftQuery,
                maxLength: 500,
                placeholder: placeholder,
                autoFocus: false,
                onSubmit: {
                    debounceTask?.cancel()
                    if query != draftQuery {
                        query = draftQuery
                    }
                },
                onCancel: {
                    debounceTask?.cancel()
                    draftQuery = ""
                    if !query.isEmpty {
                        query = ""
                    }
                }
            )
            if !draftQuery.isEmpty {
                Button {
                    debounceTask?.cancel()
                    draftQuery = ""
                    if !query.isEmpty {
                        query = ""
                    }
                } label: {
                    LucideIcon(.x, size: 13)
                }
                .buttonStyle(IconButtonStyle(dimension: 22))
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 34)
        .background(RoundedRectangle(cornerRadius: 8).fill(palette.elevated.color))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.borderStrong.color, lineWidth: 1))
        .onChange(of: query) { next in
            if next != draftQuery {
                debounceTask?.cancel()
                draftQuery = next
            }
        }
        .onChange(of: draftQuery) { next in
            debounceTask?.cancel()
            if next.isEmpty {
                if !query.isEmpty {
                    query = ""
                }
            } else {
                debounceTask = Task { @MainActor in
                    try? await Task.sleep(nanoseconds: 150_000_000)
                    guard !Task.isCancelled else { return }
                    if query != next {
                        query = next
                    }
                }
            }
        }
        .onDisappear {
            debounceTask?.cancel()
        }
    }
}

struct WorkspaceActiveFilterPillBanner: View {
    @Environment(\.agentHubPalette) private var palette
    let filter: ProjectWorkspaceFilter
    let onClear: () -> Void

    init(filter: ProjectWorkspaceFilter, onClear: @escaping () -> Void) {
        self.filter = filter
        self.onClear = onClear
    }

    var body: some View {
        if case let .workspace(filterKey, includeSub) = filter {
            HStack(spacing: 6) {
                LucideIcon(.folderGit2, size: 12)
                    .foregroundStyle(palette.accent.color)
                let baseName: String = ProjectWorkspaceEngine.compactDisplayName(for: filterKey)
                let filterLabel: String = includeSub ? "\(baseName)（含子目录）" : baseName
                Text(filterLabel)
                    .font(DesignFonts.body(11, weight: .medium))
                    .foregroundStyle(palette.textSecondary.color)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Button(action: onClear) {
                    LucideIcon(.x, size: 12)
                        .foregroundStyle(palette.textMuted.color)
                        .frame(width: 20, height: 20)
                        .contentShape(Rectangle())
                }
                .buttonStyle(PlainHitButtonStyle())
                .accessibilityLabel("清除工作区筛选")
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(palette.accentSoft.color))
        }
    }
}

struct WorkspaceArchivedToggleRow: View {
    @Environment(\.agentHubPalette) private var palette
    @Binding var isOpen: Bool
    let archivedCount: Int

    init(isOpen: Binding<Bool>, archivedCount: Int) {
        self._isOpen = isOpen
        self.archivedCount = archivedCount
    }

    var body: some View {
        Button {
            isOpen.toggle()
        } label: {
            HStack(spacing: 8) {
                LucideIcon(isOpen ? .chevronDown : .chevronRight, size: 14)
                    .foregroundStyle((isOpen ? palette.accent : palette.textMuted).color)
                Text("已归档")
                    .font(DesignFonts.body(12, weight: .medium))
                    .foregroundStyle(palette.textMuted.color)
                Spacer()
                if isOpen {
                    Text("\(archivedCount)")
                        .font(DesignFonts.body(11, weight: .medium))
                        .foregroundStyle(palette.textMuted.color)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 1)
                        .background(Capsule().fill(palette.elevated.color))
                }
            }
            .padding(.vertical, 6)
            .padding(.horizontal, 10)
            .frame(minHeight: 32)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainHitButtonStyle())
    }
}

struct WorkspaceEmptyMatchPlaceholder: View {
    @Environment(\.agentHubPalette) private var palette

    init() {}

    var body: some View {
        Text("无匹配会话")
            .font(DesignFonts.body(12))
            .foregroundStyle(palette.textMuted.color)
            .padding(.vertical, 12)
            .padding(.horizontal, 10)
    }
}

struct WorkspaceGroupedSessionRows<Item: Identifiable & Equatable & Sendable, RowContent: View>: View {
    let groups: [ProjectWorkspaceGroup<Item>]
    @Binding var collapsedKeys: Set<ProjectWorkspaceKey>
    @Binding var workspaceFilter: ProjectWorkspaceFilter
    let isArchived: Bool
    let onSelectAllInGroup: ((ProjectWorkspaceGroup<Item>) -> Void)?
    let onCopyPath: (String) -> Void
    @ViewBuilder let rowContent: (Item, ProjectWorkspaceGroup<Item>) -> RowContent

    init(
        groups: [ProjectWorkspaceGroup<Item>],
        collapsedKeys: Binding<Set<ProjectWorkspaceKey>>,
        workspaceFilter: Binding<ProjectWorkspaceFilter>,
        isArchived: Bool = false,
        onSelectAllInGroup: ((ProjectWorkspaceGroup<Item>) -> Void)?,
        onCopyPath: @escaping (String) -> Void,
        @ViewBuilder rowContent: @escaping (Item, ProjectWorkspaceGroup<Item>) -> RowContent
    ) {
        self.groups = groups
        self._collapsedKeys = collapsedKeys
        self._workspaceFilter = workspaceFilter
        self.isArchived = isArchived
        self.onSelectAllInGroup = onSelectAllInGroup
        self.onCopyPath = onCopyPath
        self.rowContent = rowContent
    }

    var body: some View {
        ForEach(groups) { group in
            let expanded = !collapsedKeys.contains(group.key)
            ProjectWorkspaceGroupHeaderView(
                displayName: group.displayName,
                fullPath: group.fullPath,
                count: group.items.count,
                status: isArchived ? .idle : group.aggregateStatus,
                expanded: expanded,
                isFilteredToThisGroup: workspaceFilter.selectedKey == group.key,
                onToggleExpanded: {
                    if expanded {
                        collapsedKeys.insert(group.key)
                    } else {
                        collapsedKeys.remove(group.key)
                    }
                },
                onFilterOnlyThisGroup: {
                    if workspaceFilter.selectedKey == group.key {
                        workspaceFilter = .all
                    } else {
                        workspaceFilter = .workspace(group.key, includeSubdirectories: false)
                    }
                },
                onSelectAllInGroup: onSelectAllInGroup.map { handler in
                    { handler(group) }
                },
                onCopyPath: onCopyPath
            )
            if expanded {
                ForEach(group.items) { item in
                    rowContent(item, group)
                }
            }
        }
    }
}

struct WorkspaceArchivedExpandedSection<Content: View>: View {
    @Environment(\.agentHubPalette) private var palette
    @Binding var isOpen: Bool
    let archivedCount: Int
    @ViewBuilder let content: () -> Content

    init(
        isOpen: Binding<Bool>,
        archivedCount: Int,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self._isOpen = isOpen
        self.archivedCount = archivedCount
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            WorkspaceArchivedToggleRow(isOpen: $isOpen, archivedCount: archivedCount)
            content()
        }
        .padding(.top, 8)
        .overlay(alignment: .top) {
            Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
        }
    }
}

struct WorkspaceArchivedClosedFooter: View {
    @Environment(\.agentHubPalette) private var palette
    @Binding var isOpen: Bool
    let archivedCount: Int

    init(isOpen: Binding<Bool>, archivedCount: Int) {
        self._isOpen = isOpen
        self.archivedCount = archivedCount
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            WorkspaceArchivedToggleRow(isOpen: $isOpen, archivedCount: archivedCount)
        }
        .padding(.top, 8)
        .overlay(alignment: .top) {
            Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
        }
    }
}

// MARK: - Itemized Batch Preview & Single-Session Delete Confirm Dialog Content

struct SessionBatchPreviewDialogContentView: View {
    @Environment(\.agentHubPalette) private var palette
    let preview: SessionBatchPreview
    let busy: Bool
    let onCancel: () -> Void
    let onConfirm: () -> Void

    init(
        preview: SessionBatchPreview,
        busy: Bool,
        onCancel: @escaping () -> Void,
        onConfirm: @escaping () -> Void
    ) {
        self.preview = preview
        self.busy = busy
        self.onCancel = onCancel
        self.onConfirm = onConfirm
    }

    var body: some View {
        let allowed = preview.allowedCount
        let blocked = preview.blockedCount
        let formattedTotalBytes = SessionStorageFormatter.formatThousands(preview.totalBytes)
        let descendantPart: String = preview.descendantCount > 0
            ? "，含 \(preview.descendantCount) 个后代线程"
            : ""
        let actionNote: String = preview.operation == .delete
            ? "仅删除下列会话数据，工作目录和配置保留。"
            : "确认后更新所选线程的归档状态。"
        let summaryText: String =
            "已定位 \(allowed) 项，定位失败 \(blocked) 项\(descendantPart)，共 \(preview.fileCount) 个文件 · \(formattedTotalBytes) 字节。\(actionNote)"

        VStack(alignment: .leading, spacing: 12) {
            Text("\(preview.operation.label)所选线程")
                .font(DesignFonts.body(16, weight: .semibold))
                .foregroundStyle(palette.textPrimary.color)

            Text(summaryText)
                .font(DesignFonts.body(13))
                .foregroundStyle(palette.textSecondary.color)

            ScrollView(.vertical) {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(Array(preview.items.enumerated()), id: \.offset) { _, item in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(item.title)
                                .font(DesignFonts.body(13, weight: .semibold))
                                .foregroundStyle(palette.textPrimary.color)
                            Text(item.id)
                                .font(DesignFonts.mono(11))
                                .foregroundStyle(palette.textMuted.color)

                            if let descendants = item.descendants, !descendants.isEmpty {
                                Text("同时删除 \(descendants.count) 个后代线程")
                                    .font(DesignFonts.body(12))
                                    .foregroundStyle(palette.textSecondary.color)
                                ForEach(descendants, id: \.self) { descId in
                                    Text(descId)
                                        .font(DesignFonts.mono(11))
                                        .foregroundStyle(palette.textMuted.color)
                                }
                            }

                            ForEach(item.paths, id: \.self) { path in
                                DeletePathCodeBlockView(path)
                            }

                            Text("\(SessionStorageFormatter.formatThousands(item.bytes)) 字节")
                                .font(DesignFonts.body(12))
                                .foregroundStyle(palette.textMuted.color)

                            ForEach(item.warnings ?? [], id: \.self) { warning in
                                Text(warning)
                                    .font(DesignFonts.body(12))
                                    .foregroundStyle(palette.errFg.color)
                            }

                            if !item.allowed {
                                Text(item.reason ?? "定位失败")
                                    .font(DesignFonts.body(12))
                                    .foregroundStyle(palette.errFg.color)
                            }
                        }
                        .padding(.vertical, 6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            .frame(maxHeight: 280)

            HStack(spacing: 8) {
                Spacer()
                Button("取消", action: onCancel)
                    .buttonStyle(SecondaryButtonStyle())
                    .disabled(busy)

                if preview.operation == .delete {
                    Button(busy ? "正在处理…" : "确认\(preview.operation.label) \(allowed) 项", action: onConfirm)
                        .buttonStyle(DangerButtonStyle())
                        .disabled(allowed == 0 || busy)
                } else {
                    Button(busy ? "正在处理…" : "确认\(preview.operation.label) \(allowed) 项", action: onConfirm)
                        .buttonStyle(PrimaryButtonStyle())
                        .disabled(allowed == 0 || busy)
                }
            }
        }
    }
}
