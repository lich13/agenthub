import AppKit
import SwiftUI

// MARK: - Session Search Floating Trigger & ⌘F Modal

enum SessionSearchMatchKind {
    static func label(for kind: String) -> String {
        switch kind {
        case "metadata", "session", "thread_info": "线程信息"
        case "message": "消息"
        case "user", "user_message", "user_message_chunk": "用户消息"
        case "assistant", "assistant_message", "agent_message_chunk": "助手回复"
        case "thinking", "reasoning", "agent_thought_chunk": "思考"
        case "plan": "计划"
        case "tool", "tool_call", "tool_call_update", "tool_reference": "工具"
        case "tool_result": "工具结果"
        case "command": "命令"
        case "request_user_input", "interaction": "提问"
        case "request_user_input_result": "回答"
        case "subagent", "subagent_activity": "子智能体"
        case "compaction", "branch_summary", "chat_history_collapsed": "压缩摘要"
        case "system": "系统"
        default: "内容"
        }
    }
}

struct FloatingSearchPillButton: View {
    @Environment(\.agentHubPalette) private var palette
    let action: () -> Void

    init(action: @escaping () -> Void) {
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                LucideIcon(.search, size: 14)
                    .foregroundStyle(palette.accent.color)
                Text("搜索")
                    .font(DesignFonts.body(12, weight: .medium))
                    .foregroundStyle(palette.textSecondary.color)
                Text("⌘F")
                    .font(DesignFonts.mono(11))
                    .foregroundStyle(palette.textMuted.color)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(
                        RoundedRectangle(cornerRadius: CornerRadius.small, style: .continuous)
                            .fill(palette.surface.color)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: CornerRadius.small, style: .continuous)
                            .strokeBorder(palette.borderSubtle.color, lineWidth: 1)
                    )
            }
            .padding(.horizontal, 11)
            .frame(minHeight: 32)
            .background(
                Capsule()
                    .fill(palette.elevated.color)
            )
            .overlay(
                Capsule()
                    .strokeBorder(palette.borderStrong.color, lineWidth: 1)
            )
            .shadow(
                color: palette.shadow2.color.color,
                radius: palette.shadow2.radius,
                x: palette.shadow2.x,
                y: palette.shadow2.y
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainHitButtonStyle())
        .accessibilityLabel("搜索会话")
    }
}

struct SessionSearchModalView: View {
    @Environment(\.agentHubPalette) private var palette
    @ObservedObject var store: RuntimeConnectionStore
    let provider: SessionProvider
    let currentSessionKey: String?
    let onSelectResult: (SessionSearchResult) -> Void
    let onClose: () -> Void

    @State private var query: String = ""
    @State private var scope: SearchScope
    @State private var results: [SessionSearchResult] = []
    @State private var resultsTarget: SearchTarget?
    @State private var warnings: [String] = []
    @State private var truncated: Bool = false
    @State private var loading: Bool = false
    @State private var errorText: String?
    @State private var selectedIndex: Int = 0
    @State private var searchTask: Task<Void, Never>?
    @State private var searchEpoch: UInt64 = 0

    /// Everything a result list depends on. The previous list stays visible while a new search runs,
    /// but it can only be opened when it still answers the current target.
    private struct SearchTarget: Equatable {
        let machineScope: String
        let revision: UInt64
        let provider: SessionProvider
        let scope: SearchScope
        let sessionKey: String?
        let query: String
    }

    private var currentTarget: SearchTarget {
        SearchTarget(
            machineScope: store.machineScope,
            revision: store.revision,
            provider: provider,
            scope: scope,
            sessionKey: scope == .thread ? currentSessionKey : nil,
            query: query.trimmingCharacters(in: .whitespacesAndNewlines)
        )
    }

    private var resultsAreCurrent: Bool { resultsTarget == currentTarget }

    init(
        store: RuntimeConnectionStore,
        provider: SessionProvider,
        currentSessionKey: String?,
        onSelectResult: @escaping (SessionSearchResult) -> Void,
        onClose: @escaping () -> Void
    ) {
        self.store = store
        self.provider = provider
        self.currentSessionKey = currentSessionKey
        self.onSelectResult = onSelectResult
        self.onClose = onClose
        self._scope = State(initialValue: currentSessionKey != nil ? .thread : .provider)
    }

    var body: some View {
        GeometryReader { geo in
            let topInset = min(64, max(16, floor(geo.size.height * 0.06)))
            let bottomMargin: CGFloat = 20
            let modalWidth = min(680, max(300, geo.size.width - 32))
            let modalHeight = min(680, max(240, geo.size.height - topInset - bottomMargin))

            ZStack(alignment: .top) {
                ModalScopePresenceView()
                    .frame(width: 0, height: 0)
                ModalEscapeAndFocusMonitorView(onEscape: onClose)
                    .frame(width: 0, height: 0)

                Color.black.opacity(0.46)
                    .ignoresSafeArea()
                    .onTapGesture(perform: onClose)

                VStack(alignment: .leading, spacing: 12) {
                    // 38pt Capsule Search Input + Close
                    HStack(spacing: 10) {
                        HStack(spacing: 8) {
                            LucideIcon(.search, size: 16)
                                .foregroundStyle(palette.textMuted.color)
                            IMEGuardedInlineTextField(
                                text: $query,
                                maxLength: 500,
                                placeholder: scope == .thread ? "搜索当前线程内容…" : "搜索当前 Provider 全部会话…",
                                autoFocus: true,
                                onSubmit: { confirmCurrentSelection() },
                                onCancel: { onClose() },
                                onMoveUp: { moveSelection(-1) },
                                onMoveDown: { moveSelection(1) }
                            )
                            if !query.isEmpty {
                                Button {
                                    query = ""
                                } label: {
                                    LucideIcon(.x, size: 14)
                                }
                                .buttonStyle(IconButtonStyle(dimension: 24))
                                .accessibilityLabel("清除搜索内容")
                            }
                        }
                        .padding(.horizontal, 14)
                        .frame(height: 38)
                        .background(Capsule().fill(palette.surface.color))
                        .overlay(Capsule().strokeBorder(palette.borderStrong.color, lineWidth: 1))

                        Button(action: onClose) {
                            LucideIcon(.x, size: 17)
                        }
                        .buttonStyle(IconButtonStyle(dimension: 34))
                        .accessibilityLabel("关闭搜索")
                    }

                    // Scope Switcher
                    HStack(spacing: 8) {
                        scopeButton(.thread, label: "当前线程", disabled: currentSessionKey == nil)
                        scopeButton(.provider, label: "当前 Provider", disabled: false)
                        Spacer()
                        if loading {
                            Text("正在搜索…")
                                .font(DesignFonts.body(12))
                                .foregroundStyle(palette.textMuted.color)
                        } else if !results.isEmpty {
                            Text("\(results.count) 条结果\(truncated ? "（已截断）" : "")")
                                .font(DesignFonts.body(12))
                                .foregroundStyle(palette.textMuted.color)
                        }
                    }

                    if let errorText {
                        Text(errorText)
                            .font(DesignFonts.body(12))
                            .foregroundStyle(palette.errFg.color)
                    }
                    if !warnings.isEmpty {
                        Text(warnings.joined(separator: "；"))
                            .font(DesignFonts.body(12))
                            .foregroundStyle(palette.warnFg.color)
                            .lineLimit(3)
                            .opacity(resultsAreCurrent ? 1 : 0.5)
                    }

                    ScrollViewReader { scrollProxy in
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: 6) {
                                if resultsAreCurrent && results.isEmpty {
                                    Text("未找到匹配内容")
                                        .font(DesignFonts.body(13))
                                        .foregroundStyle(palette.textMuted.color)
                                        .padding(.vertical, 20)
                                }
                                ForEach(Array(results.enumerated()), id: \.element.resultId) { index, item in
                                    let active = (index == selectedIndex)
                                    Button {
                                        selectedIndex = index
                                        confirmCurrentSelection()
                                    } label: {
                                        VStack(alignment: .leading, spacing: 4) {
                                            HStack(spacing: 6) {
                                                StatusChip(SessionSearchMatchKind.label(for: item.matchKind), tone: .info)
                                                Text(item.title)
                                                    .font(DesignFonts.body(13, weight: .semibold))
                                                    .foregroundStyle(palette.textPrimary.color)
                                                    .lineLimit(1)
                                                Spacer()
                                            }
                                            Text(item.snippet)
                                                .font(DesignFonts.body(12))
                                                .foregroundStyle(palette.textSecondary.color)
                                                .lineLimit(2)
                                        }
                                        .padding(10)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .background(
                                            RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                                                .fill((active ? palette.selected : palette.surface).color)
                                        )
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(PlainHitButtonStyle())
                                    .accessibilityAddTraits(active ? .isSelected : [])
                                    .id(item.resultId)
                                }
                            }
                            .opacity(resultsAreCurrent ? 1 : 0.5)
                            .disabled(!resultsAreCurrent)
                        }
                        .onChange(of: selectedIndex) { nextIdx in
                            if results.indices.contains(nextIdx) {
                                scrollProxy.scrollTo(results[nextIdx].resultId)
                            }
                        }
                    }

                    // Footer Navigation Controls
                    HStack(spacing: 8) {
                        Button {
                            moveSelection(-1)
                        } label: {
                            LucideIcon(.arrowUp, size: 15)
                        }
                        .buttonStyle(IconButtonStyle(dimension: 30))
                        .disabled(results.isEmpty || !resultsAreCurrent)
                        .accessibilityLabel("上一条结果")

                        Button {
                            moveSelection(1)
                        } label: {
                            LucideIcon(.arrowDown, size: 15)
                        }
                        .buttonStyle(IconButtonStyle(dimension: 30))
                        .disabled(results.isEmpty || !resultsAreCurrent)
                        .accessibilityLabel("下一条结果")

                        Text("↑↓ 切换 · Enter 跳转 · Esc 关闭")
                            .font(DesignFonts.body(11))
                            .foregroundStyle(palette.textMuted.color)
                        Spacer()
                    }
                }
                .padding(18)
                .frame(width: modalWidth, height: modalHeight)
                .background(
                    RoundedRectangle(cornerRadius: CornerRadius.modal, style: .continuous)
                        .fill(palette.elevated.color)
                        // On the whole window every row and button would cast one too.
                        .shadow(color: Color.black.opacity(0.24), radius: 16, x: 0, y: 6)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: CornerRadius.modal, style: .continuous)
                        .strokeBorder(palette.borderStrong.color, lineWidth: 1)
                )
                .padding(.top, topInset)
            }
        }
        .onExitCommand {
            if !AppInputCompositionGuard.responderHasMarkedText() {
                onClose()
            }
        }
        .task(id: "\(store.machineScope)#\(store.revision)") {
            clearResults()
            scheduleDebouncedSearch()
        }
        .onChange(of: query) { _ in scheduleDebouncedSearch() }
        .onChange(of: scope) { _ in scheduleDebouncedSearch() }
        .onChange(of: currentSessionKey) { nextKey in
            if nextKey == nil && scope == .thread {
                scope = .provider
            } else if scope == .thread {
                scheduleDebouncedSearch()
            }
        }
        .onDisappear { searchTask?.cancel() }
    }

    private func scopeButton(_ target: SearchScope, label: String, disabled: Bool) -> some View {
        let active = (scope == target)
        return Button {
            scope = target
        } label: {
            Text(label)
                .font(DesignFonts.body(12, weight: active ? .semibold : .regular))
                .foregroundStyle((active ? palette.accent : palette.textSecondary).color)
                .padding(.horizontal, 10)
                .frame(height: 28)
                .background(
                    Capsule().fill((active ? palette.accentSoft : palette.surface).color)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(PlainHitButtonStyle())
        .disabled(disabled)
    }

    private func moveSelection(_ step: Int) {
        guard resultsAreCurrent, !results.isEmpty else { return }
        selectedIndex = max(0, min(results.count - 1, selectedIndex + step))
    }

    private func confirmCurrentSelection() {
        guard resultsAreCurrent, results.indices.contains(selectedIndex) else { return }
        onSelectResult(results[selectedIndex])
        onClose()
    }

    private func clearResults() {
        results = []
        resultsTarget = nil
        warnings = []
        truncated = false
        selectedIndex = 0
    }

    private func scheduleDebouncedSearch() {
        searchTask?.cancel()
        searchEpoch &+= 1
        let epoch = searchEpoch
        let target = currentTarget
        errorText = nil
        if target.query.isEmpty { clearResults() }
        loading = !target.query.isEmpty && !resultsAreCurrent
        guard loading else { return }
        searchTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 200_000_000)
            guard !Task.isCancelled, searchEpoch == epoch else { return }
            await runSearch(target, epoch: epoch)
        }
    }

    private func runSearch(_ target: SearchTarget, epoch: UInt64) async {
        defer {
            if searchEpoch == epoch {
                loading = false
            }
        }
        let req = SessionSearchRequest(
            provider: target.provider,
            scope: target.scope,
            sessionKey: target.sessionKey,
            query: target.query,
            limit: 200 // The service returns at most 200 matches in total.
        )
        do {
            let resp: SessionSearchResponse = try await store.rpc(
                "sessions.search", args: RPCRequestEnvelope(request: req), at: target.revision
            )
            guard !Task.isCancelled, searchEpoch == epoch, target == currentTarget else { return }
            results = resp.results
            resultsTarget = target
            warnings = resp.warnings ?? []
            truncated = resp.truncated
            selectedIndex = 0
        } catch {
            guard !Task.isCancelled, searchEpoch == epoch, store.revision == target.revision else { return }
            clearResults()
            errorText = error.localizedDescription
        }
    }
}
