import AppKit
import SwiftUI

// MARK: - Subagent Summary Bar Below Detail Glass Header

struct SubagentSummaryBarView: View {
    @Environment(\.agentHubPalette) private var palette
    let provider: SessionProvider
    let collection: SubagentCollection?
    let isSupported: Bool
    let capabilitiesReady: Bool
    let onTogglePanel: (NSResponder?) -> Void

    @State private var triggerAnchorView: NSView?

    init(
        provider: SessionProvider,
        collection: SubagentCollection?,
        isSupported: Bool = true,
        capabilitiesReady: Bool = true,
        onTogglePanel: @escaping (NSResponder?) -> Void
    ) {
        self.provider = provider
        self.collection = collection
        self.isSupported = isSupported
        self.capabilitiesReady = capabilitiesReady
        self.onTogglePanel = onTogglePanel
    }

    static func shouldDisplay(
        provider: SessionProvider,
        collection: SubagentCollection?,
        isSupported: Bool,
        capabilitiesReady: Bool = true
    ) -> Bool {
        guard capabilitiesReady else {
            return false
        }
        guard isSupported else {
            return provider == .codex
        }
        guard let collection else {
            return false
        }
        if collection.agents.isEmpty && collection.complete {
            return false
        }
        return !collection.agents.isEmpty || !collection.complete
    }

    static func summaryHeaderTitle(provider: SessionProvider) -> String {
        provider == .claudeCode ? "本会话子智能体" : "子智能体"
    }

    @State private var isHovered: Bool = false

    var body: some View {
        if Self.shouldDisplay(
            provider: provider,
            collection: collection,
            isSupported: isSupported,
            capabilitiesReady: capabilitiesReady
        ) {
            if isSupported, let collection {
                let totalCount = collection.agents.count
                let counts = collection.counts
                let countFor: (String) -> Int = { key in
                    counts[key] ?? collection.agents.filter { $0.status == key }.count
                }
                let runningCount = countFor("running")
                let completedCount = countFor("completed")
                let creatingCount = countFor("creating")
                let failedCount = countFor("failed")
                let interruptedCount = countFor("interrupted")
                let unknownCount = countFor("unknown")
                let unavailableCount = collection.agents.filter { !$0.available }.count
                let baseFg = (isHovered ? palette.textPrimary : palette.textMuted).color

                Button {
                    let responder = triggerAnchorView?.window?.firstResponder ?? triggerAnchorView
                    onTogglePanel(responder)
                } label: {
                    HStack(alignment: .center, spacing: 8) {
                        LucideIcon(.bot, size: 16)
                            .foregroundStyle(baseFg)

                        FlowButtonRow(spacing: 8, lineSpacing: 4) {
                            Text(Self.summaryHeaderTitle(provider: provider))
                                .font(DesignFonts.body(12, weight: .medium))
                                .foregroundStyle(baseFg)
                            if provider == .claudeCode {
                                Text("\(totalCount)")
                                    .font(DesignFonts.body(12, weight: .medium))
                                    .foregroundStyle(baseFg)
                            } else {
                                let segments: [(id: String, text: String, isRunning: Bool, isError: Bool)] = {
                                    var items: [(String, String, Bool, Bool)] = []
                                    if runningCount > 0 { items.append(("running", "\(runningCount) 个运行中", true, false)) }
                                    if completedCount > 0 { items.append(("completed", "\(completedCount) 个已完成", false, false)) }
                                    if creatingCount > 0 { items.append(("creating", "\(creatingCount) 个创建中", false, false)) }
                                    if failedCount > 0 { items.append(("failed", "\(failedCount) 个失败", false, true)) }
                                    if interruptedCount > 0 { items.append(("interrupted", "\(interruptedCount) 个已中断", false, false)) }
                                    if unknownCount > 0 { items.append(("unknown", "\(unknownCount) 个状态未知", false, false)) }
                                    if unavailableCount > 0 { items.append(("unavailable", "\(unavailableCount) 个不可用", false, true)) }
                                    return items
                                }()

                                ForEach(Array(segments.enumerated()), id: \.element.id) { index, seg in
                                    if index > 0 {
                                        Text("·")
                                            .font(DesignFonts.body(12, weight: .medium))
                                            .foregroundStyle(baseFg)
                                    }
                                    if seg.isRunning {
                                        HStack(spacing: 6) {
                                            RunningIndicator(size: 13)
                                            Text(seg.text)
                                                .font(DesignFonts.body(12, weight: .semibold))
                                                .foregroundStyle(palette.accent.color)
                                        }
                                    } else {
                                        Text(seg.text)
                                            .font(DesignFonts.body(12, weight: .medium))
                                            .foregroundStyle(seg.isError ? palette.errFg.color : baseFg)
                                    }
                                }
                            }
                        }

                        Spacer(minLength: 0)

                        LucideIcon(.chevronRight, size: 14)
                            .foregroundStyle(baseFg)
                    }
                    .frame(minHeight: 28)
                    .padding(.vertical, 6)
                    .padding(.horizontal, 18)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(palette.surface.color)
                    .overlay(alignment: .bottom) {
                        Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
                    }
                    .background(
                        SubagentResponderProbeView { v in
                            triggerAnchorView = v
                        }
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(PlainHitButtonStyle())
                .onHover { isHovered = $0 }
                .accessibilityLabel(provider == .claudeCode ? "本会话子智能体" : "查看直属子智能体")
            } else if capabilitiesReady && !isSupported && provider == .codex {
                HStack {
                    Text("更新当前机器服务后可查看子智能体汇总。")
                        .font(DesignFonts.body(12))
                        .foregroundStyle(palette.textMuted.color)
                    Spacer()
                }
                .padding(.vertical, 7)
                .padding(.horizontal, 20)
                .background(palette.surface.color)
                .overlay(alignment: .bottom) {
                    Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
                }
            }
        }
    }
}

/// Grows to eight lines, then scrolls, so a long delegation stays readable without pushing the conversation out.
struct SubagentDelegationTextView: View {
    let text: String

    var body: some View {
        Text(text)
            .font(DesignFonts.body(12))
            .lineLimit(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .hidden()
            .overlay(
                ScrollView {
                    Text(text)
                        .font(DesignFonts.body(12))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            )
    }
}

private final class SubagentFocusAnchorNSView: NSView {
    override var acceptsFirstResponder: Bool { true }
}

private struct SubagentResponderProbeView: NSViewRepresentable {
    let onAttach: (NSView) -> Void

    func makeNSView(context: Context) -> NSView {
        let v = SubagentFocusAnchorNSView(frame: .zero)
        DispatchQueue.main.async { onAttach(v) }
        return v
    }

    func updateNSView(_ nsView: NSView, context: Context) {}
}

// MARK: - 420pt Subagent Docked / Overlay Drawer (Codex Nested Stack & Claude FlatrecordedOnly)

struct SubagentPanelView: View {
    @Environment(\.agentHubPalette) private var palette
    @ObservedObject var store: RuntimeConnectionStore
    let provider: SessionProvider
    let rootSessionKey: String
    let collection: SubagentCollection?
    let initialAgent: SubagentActivity?
    let scheme: ColorSchemeKind
    let workspace: WorkspaceId
    var isModalOverlay: Bool
    var restoreFocusResponder: NSResponder?
    let onClose: () -> Void

    enum NavigationFrame: Equatable {
        case list(parent: SubagentActivity?, collection: SubagentCollection?)
        case detail(SubagentActivity)
    }

    @StateObject private var panelController: SubagentPanelController

    init(
        store: RuntimeConnectionStore,
        provider: SessionProvider,
        rootSessionKey: String,
        collection: SubagentCollection?,
        initialAgent: SubagentActivity? = nil,
        scheme: ColorSchemeKind,
        workspace: WorkspaceId,
        isModalOverlay: Bool = false,
        restoreFocusResponder: NSResponder? = nil,
        onClose: @escaping () -> Void
    ) {
        _panelController = StateObject(
            wrappedValue: SubagentPanelController(
                store: store,
                provider: provider,
                rootSessionKey: rootSessionKey,
                initialAgent: initialAgent
            )
        )
        self.store = store
        self.provider = provider
        self.rootSessionKey = rootSessionKey
        self.collection = collection
        self.initialAgent = initialAgent
        self.scheme = scheme
        self.workspace = workspace
        self.isModalOverlay = isModalOverlay
        self.restoreFocusResponder = restoreFocusResponder
        self.onClose = onClose
    }

    var currentAgent: SubagentActivity? {
        panelController.currentAgent
    }

    private var activeListCollection: SubagentCollection? {
        if case let .list(_, nestedCollection)? = panelController.frameStack.last {
            return nestedCollection ?? collection
        }
        return collection
    }

    var body: some View {
        VStack(spacing: 0) {
            // Drawer Header
            HStack(spacing: 8) {
                if !panelController.frameStack.isEmpty {
                    Button {
                        popAgent()
                    } label: {
                        LucideIcon(.arrowLeft, size: 16)
                    }
                    .buttonStyle(IconButtonStyle(dimension: 30))
                    .overlay(SubagentKeyTargetView(cornerRadius: CornerRadius.control, onActivate: { popAgent() }))
                    .accessibilityLabel("返回上一级")
                }

                LucideIcon(.bot, size: 16)
                    .foregroundStyle(palette.accent.color)

                let agentCount: Int = activeListCollection?.agents.count ?? 0
                let listTitle: String = provider == .claudeCode
                    ? "本会话子智能体 (\(agentCount))"
                    : "直属子智能体 (\(agentCount))"
                let headerTitle: String = currentAgent?.name ?? listTitle
                Text(headerTitle)
                    .font(DesignFonts.body(13, weight: .semibold))
                    .kerning(-0.001)
                    .foregroundStyle(palette.textPrimary.color)
                    .lineLimit(1)
                    .truncationMode(.middle)

                if let current = currentAgent {
                    StatusChip(subagentStatusLabel(current.status), tone: subagentTone(current.status))
                }

                Spacer(minLength: 4)

                Button(action: onClose) {
                    LucideIcon(.x, size: 16)
                }
                .buttonStyle(IconButtonStyle(dimension: 30))
                .overlay(SubagentKeyTargetView(cornerRadius: CornerRadius.control, onActivate: onClose))
                .accessibilityLabel("关闭子智能体面板")
            }
            .padding(.horizontal, 14)
            .frame(height: 48)
            .background(palette.surface.color)
            .overlay(alignment: .bottom) {
                Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
            }

            if let current = currentAgent {
                // Child Codex / Antigravity subagent uses its OWN direct subagents collection (L0 -> L1 -> L2)
                if provider == .codex || provider == .antigravity,
                   let childCol = panelController.currentDetailSubagents,
                   SubagentSummaryBarView.shouldDisplay(provider: provider, collection: childCol, isSupported: true)
                {
                    SubagentSummaryBarView(
                        provider: provider,
                        collection: childCol,
                        isSupported: true
                    ) { _ in
                        panelController.pushChildList(parent: current, collection: childCol)
                    }
                }

                if let del = current.delegation, !del.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Button {
                            panelController.delegationExpanded.toggle()
                        } label: {
                            HStack(spacing: 6) {
                                LucideIcon(panelController.delegationExpanded ? .chevronDown : .chevronRight, size: 14)
                                Text("委派内容")
                                    .font(DesignFonts.body(12, weight: .medium))
                                Spacer()
                            }
                            .foregroundStyle(palette.textSecondary.color)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(PlainHitButtonStyle())
                        .overlay(
                            SubagentKeyTargetView(cornerRadius: CornerRadius.small) { panelController.delegationExpanded.toggle() }
                                .padding(.horizontal, -6)
                                .padding(.vertical, -4)
                        )
                        .accessibilityValue(panelController.delegationExpanded ? "已展开" : "已折叠")

                        if panelController.delegationExpanded {
                            SubagentDelegationTextView(text: VisibleMarkdownEngine.visibleMarkdown(del))
                                .foregroundStyle(palette.textSecondary.color)
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(palette.surface.color)
                    .overlay(alignment: .bottom) {
                        Rectangle().fill(palette.borderSubtle.color).frame(height: 1)
                    }
                }
                if let errorText = panelController.errorText {
                    Text(errorText)
                        .font(DesignFonts.body(12))
                        .foregroundStyle(palette.errFg.color)
                        .padding(12)
                }
                let coord = panelController.coordinator
                ZStack(alignment: .top) {
                    ZStack(alignment: .leading) {
                        ConversationReaderTableView(
                            coordinator: coord,
                            rows: panelController.rows,
                            scheme: scheme,
                            workspace: workspace,
                            sessionScopeKey: panelController.readerScopeKey(for: current),
                            sessionProvider: provider,
                            sessionKey: current.agentId ?? rootSessionKey,
                            rootThreadId: (provider == .codex || provider == .antigravity) ? rootSessionKey : nil,
                            hasTimelineRail: !panelController.timelineEntries.isEmpty,
                            isSubagent: true,
                            canLoadOlder: panelController.hasMoreOlder && panelController.beforeCursor != nil,
                            isLoadingOlder: panelController.loadingOlder,
                            isLoadOlderBlockedByError: panelController.loadOlderError != nil || panelController.errorText != nil
                        )

                        if panelController.rows.isEmpty && panelController.errorText == nil {
                            HStack(spacing: 8) {
                                if panelController.loading {
                                    RunningIndicator(size: 13)
                                    Text("正在读取子智能体对话…")
                                        .font(DesignFonts.body(13))
                                        .foregroundStyle(palette.textMuted.color)
                                } else {
                                    Text("暂无子智能体对话内容")
                                        .font(DesignFonts.body(13))
                                        .foregroundStyle(palette.textMuted.color)
                                }
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .allowsHitTesting(false)
                        }

                        if !panelController.timelineEntries.isEmpty {
                            TimelineRailView(
                                entries: panelController.timelineEntries,
                                activeId: panelController.activeTimelineId,
                                availableWidth: LayoutMetrics.subagentDrawerWidth,
                                loadOlder: (panelController.hasMoreOlder && panelController.beforeCursor != nil) ? {
                                    panelController.loadOlderError = nil
                                    Task { await panelController.loadOlderSubagentPageIfNeeded() }
                                } : nil,
                                loadingOlder: panelController.loadingOlder
                            ) { entry in
                                Task { await panelController.jumpToTimelineEntry(entry.id) }
                            }
                        }
                    }

                    HistoryLoadingBarView(
                        loading: panelController.loadingOlder,
                        error: panelController.loadOlderError
                    ) {
                        panelController.loadOlderError = nil
                        Task { await panelController.loadOlderSubagentPageIfNeeded() }
                    }
                }
            } else {
                // Agent List (sorted by status priority; omits generic collection.warning)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 6) {
                        let agents = Self.sortByStatusPriority(activeListCollection?.agents ?? [])
                        if agents.isEmpty {
                            Text("暂无直属子智能体")
                                .font(DesignFonts.body(13))
                                .foregroundStyle(palette.textMuted.color)
                                .padding(16)
                        } else {
                            ForEach(agents) { agent in
                                Button {
                                    pushAgent(agent)
                                } label: {
                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack {
                                            Text(VisibleMarkdownEngine.visibleMarkdown(agent.name))
                                                .font(DesignFonts.body(13, weight: .semibold))
                                                .foregroundStyle(palette.textPrimary.color)
                                            if let role = agent.role, !role.isEmpty {
                                                Text(role)
                                                    .font(DesignFonts.body(11))
                                                    .foregroundStyle(palette.textMuted.color)
                                            }
                                            Spacer()
                                            if agent.status == "running" {
                                                RunningIndicator(size: 12)
                                            }
                                            StatusChip(subagentStatusLabel(agent.status), tone: subagentTone(agent.status))
                                            if agent.available {
                                                LucideIcon(.chevronRight, size: 14)
                                                    .foregroundStyle(palette.textMuted.color)
                                            }
                                        }
                                        if let del = agent.delegation, !del.isEmpty {
                                            Text(VisibleMarkdownEngine.visibleMarkdown(del))
                                                .font(DesignFonts.body(12))
                                                .foregroundStyle(palette.textSecondary.color)
                                                .lineLimit(2)
                                        }
                                        if !agent.available, let reason = agent.unavailableReason {
                                            Text(reason)
                                                .font(DesignFonts.body(11))
                                                .foregroundStyle(palette.errFg.color)
                                        }
                                    }
                                    .padding(10)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(RoundedRectangle(cornerRadius: CornerRadius.control).fill(palette.surface.color))
                                    .overlay(RoundedRectangle(cornerRadius: CornerRadius.control).strokeBorder(palette.borderSubtle.color, lineWidth: 1))
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(PlainHitButtonStyle())
                                .disabled(!agent.available)
                                .overlay(
                                    SubagentKeyTargetView(enabled: agent.available, cornerRadius: CornerRadius.control) {
                                        pushAgent(agent)
                                    }
                                )
                            }
                        }
                    }
                    .padding(12)
                }
            }
        }
        .frame(maxWidth: LayoutMetrics.subagentDrawerWidth)
        .frame(maxHeight: .infinity)
        .background(palette.background.color)
        .overlay(alignment: .leading) {
            Rectangle().fill(palette.borderSubtle.color).frame(width: 1)
        }
        .background {
            if isModalOverlay {
                ZStack {
                    ModalScopePresenceView()
                    SubagentModalFocusTrapView(
                        restoreFocusResponder: restoreFocusResponder,
                        onEscape: onClose
                    )
                }
                .frame(width: 0, height: 0)
            }
        }
        .onExitCommand {
            if !AppInputCompositionGuard.responderHasMarkedText() {
                onClose()
            }
        }
        .onAppear {
            panelController.syncContext(provider: provider, rootSessionKey: rootSessionKey)
            if let initialAgent, panelController.frameStack.isEmpty {
                panelController.pushAgent(initialAgent)
            }
        }
        .onChange(of: rootSessionKey) { nextRoot in
            panelController.syncContext(provider: provider, rootSessionKey: nextRoot)
        }
        .task(id: "\(store.revision):\(provider.rawValue):\(rootSessionKey):\(panelController.navigationGeneration):\(currentAgent?.agentId ?? currentAgent?.id ?? "list")") {
            panelController.syncContext(provider: provider, rootSessionKey: rootSessionKey)
            guard let initial = currentAgent else { return }
            let capturedGen = panelController.navigationGeneration
            while !Task.isCancelled {
                let liveAgent = currentAgent ?? initial
                guard panelController.navigationGeneration == capturedGen,
                      liveAgent.agentId == initial.agentId
                else { break }
                if store.isWindowVisible {
                    await panelController.fetchSubagentDetail(liveAgent, generation: capturedGen)
                }
                let latestStatus = currentAgent?.status ?? liveAgent.status
                let pollNs = Self.pollingIntervalNanoseconds(provider: provider, status: latestStatus)
                try? await Task.sleep(nanoseconds: pollNs)
            }
        }
    }

    static func pollingIntervalNanoseconds(provider: SessionProvider, status: String) -> UInt64 {
        if provider == .claudeCode {
            return 5_000_000_000
        }
        return (status == "running" || status == "creating") ? 2_000_000_000 : 5_000_000_000
    }

    static func sortByStatusPriority(_ agents: [SubagentActivity]) -> [SubagentActivity] {
        func rank(_ s: String) -> Int {
            switch s {
            case "running": 0
            case "creating": 1
            case "failed": 2
            case "interrupted": 3
            case "unknown": 4
            case "completed": 5
            default: 4
            }
        }
        return agents.sorted { rank($0.status) < rank($1.status) }
    }

    func pushAgent(_ agent: SubagentActivity) {
        panelController.pushAgent(agent)
    }

    static func propagateUpdatedChildToParentList(
        popped: NavigationFrame,
        into stack: inout [NavigationFrame]
    ) {
        guard case let .detail(updatedChild) = popped,
              let childId = updatedChild.agentId,
              !stack.isEmpty,
              case .list(let parent, .some(var col)) = stack[stack.count - 1],
              let idx = col.agents.firstIndex(where: { $0.agentId == childId })
        else { return }
        var merged = updatedChild
        if merged.delegation == nil {
            merged.delegation = col.agents[idx].delegation
        }
        col.agents[idx] = merged
        var recomputed: [String: Int] = [:]
        for item in col.agents {
            recomputed[item.status, default: 0] += 1
        }
        col.counts = recomputed
        stack[stack.count - 1] = .list(parent: parent, collection: col)
    }

    func popAgent() {
        panelController.popAgent()
    }

    func subagentStatusLabel(_ status: String) -> String {
        if provider == .claudeCode && status == "unknown" {
            return "状态未知"
        }
        return switch status {
        case "creating": "创建中"
        case "running": "运行中"
        case "completed": "已完成"
        case "failed": "失败"
        case "interrupted": "已中断"
        default: "状态未知"
        }
    }

    private func subagentTone(_ status: String) -> StatusChipTone {
        switch status {
        case "running", "creating": .info
        case "completed": .success
        case "failed": .danger
        case "interrupted": .warning
        default: .neutral
        }
    }
}

@MainActor
private final class SubagentPanelController: ObservableObject {
    let store: RuntimeConnectionStore
    var provider: SessionProvider
    var rootSessionKey: String
    let coordinator: ConversationTableCoordinator

    private let subagentThreadStore = ThreadMessageStore()
    private let subagentClaudeStore = PagedEventHistoryStore<ClaudeHistoryEvent> { ev, _ in ev.id }
    private let subagentProviderStore = PagedEventHistoryStore<ProviderHistoryEvent>.forProviderEvents()

    @Published var frameStack: [SubagentPanelView.NavigationFrame] = []
    @Published var currentDetailSubagents: SubagentCollection?
    @Published var rows: [ConversationRowItem] = []
    @Published var timelineEntries: [TimelineEntry] = []
    @Published var activeTimelineId: String?
    @Published var beforeCursor: String?
    @Published var hasMoreOlder: Bool = false
    @Published var loadingOlder: Bool = false
    @Published var loadOlderError: String?
    @Published var delegationExpanded: Bool = false
    @Published var loading: Bool = false
    @Published var errorText: String?
    @Published private(set) var navigationGeneration: UInt64 = 0

    /// One entry per frame: where the frame below it was scrolled when it was covered.
    private var coveredAnchors: [ConversationTableCoordinator.ScrollAnchorSnapshot?] = []
    private var lastPollSignature: SubagentPollSignature?
    private var cachedConnection: UInt64

    private struct SubagentPollSignature: Equatable {
        let scopeKey: String
        let epoch: String
        let revision: String
        let agent: SubagentActivity?
        let subagents: SubagentCollection?
        let subagentUpdates: [String: SubagentActivity]?
    }

    init(
        store: RuntimeConnectionStore,
        provider: SessionProvider,
        rootSessionKey: String,
        initialAgent: SubagentActivity?
    ) {
        let coord = ConversationTableCoordinator(store: store)
        self.store = store
        self.provider = provider
        self.rootSessionKey = rootSessionKey
        self.coordinator = coord
        self.cachedConnection = store.revision

        coord.onOpenSubagent = { [weak self] nextSub in
            guard let self, self.provider == .codex || self.provider == .antigravity else { return }
            self.pushAgent(nextSub)
        }
        coord.onLoadOlderRequested = { [weak self] in
            guard let self, self.loadOlderError == nil, self.errorText == nil else { return }
            Task { await self.loadOlderSubagentPageIfNeeded() }
        }
        coord.onActiveTimelineChanged = { [weak self] id in
            DispatchQueue.main.async { [weak self] in
                guard let self, self.activeTimelineId != id else { return }
                self.activeTimelineId = id
            }
        }

        if let initialAgent {
            pushAgent(initialAgent)
        }
    }

    var currentAgent: SubagentActivity? {
        if case let .detail(agent)? = frameStack.last {
            return agent
        }
        return nil
    }

    func syncContext(provider nextProvider: SessionProvider, rootSessionKey nextRoot: String) {
        guard provider != nextProvider || rootSessionKey != nextRoot else { return }
        provider = nextProvider
        rootSessionKey = nextRoot
        navigationGeneration &+= 1
        frameStack = []
        coveredAnchors = []
        resetDetailSlice()
    }

    func readerScopeKey(for agent: SubagentActivity) -> String {
        "\(store.machineScope):subagent:\(rootSessionKey):\(agent.agentId ?? agent.id)"
    }

    private func historyKey(agentId: String) -> String {
        "\(store.machineScope):sub:\(rootSessionKey):\(agentId)"
    }

    private func resetDetailSlice() {
        lastPollSignature = nil
        delegationExpanded = false
        currentDetailSubagents = nil
        rows = []
        timelineEntries = []
        beforeCursor = nil
        hasMoreOlder = false
        loadingOlder = false
        loadOlderError = nil
        loading = false
        errorText = nil
    }

    func pushChildList(parent: SubagentActivity, collection: SubagentCollection) {
        push(.list(parent: parent, collection: collection))
    }

    func pushAgent(_ agent: SubagentActivity) {
        guard agent.available, let nextId = agent.agentId, !nextId.isEmpty,
              !frameStack.contains(where: {
                  if case let .detail(existing) = $0 { return existing.agentId == nextId }
                  return false
              })
        else { return }
        push(.detail(agent))
    }

    private func push(_ frame: SubagentPanelView.NavigationFrame) {
        navigationGeneration &+= 1
        coveredAnchors.append(currentAgent == nil ? nil : coordinator.captureScrollAnchor())
        frameStack.append(frame)
        resetDetailSlice()
    }

    func popAgent() {
        guard !frameStack.isEmpty else { return }
        navigationGeneration &+= 1
        let popped = frameStack.removeLast()
        let anchor = coveredAnchors.popLast() ?? nil
        SubagentPanelView.propagateUpdatedChildToParentList(popped: popped, into: &frameStack)
        resetDetailSlice()
        guard let agent = currentAgent else { return }
        if let anchor {
            coordinator.restoreAnchor(anchor, whenShowing: readerScopeKey(for: agent))
        }
        showCachedDetail(of: agent)
    }

    /// The poll for the reopened frame still runs; until it answers, show what was already loaded.
    private func showCachedDetail(of agent: SubagentActivity) {
        guard let agentId = agent.agentId, store.revision == cachedConnection else { return }
        switch provider {
        case .codex:
            let slot = subagentThreadStore.slot(for: agentId)
            if !slot.blocks.isEmpty { show(slot, agentName: agent.name) }
        case .claudeCode:
            let slot = subagentClaudeStore.slot(for: historyKey(agentId: agentId))
            if !slot.events.isEmpty { show(slot) }
        case .antigravity:
            let slot = subagentProviderStore.slot(for: historyKey(agentId: agentId))
            if !slot.events.isEmpty { show(slot, status: agent.status) }
        default:
            break
        }
    }

    private func show(_ slot: ThreadMessageSlot, agentName: String, olderPage: Bool = false) {
        showDetail(
            rows: ConversationRowBuilder.buildCodexRows(
                blocks: slot.blocks,
                showAllHistory: true,
                planFallbackTitle: agentName,
                subagentsSupported: true
            ),
            timeline: slot.timeline ?? [],
            subagents: slot.subagents,
            beforeCursor: slot.beforeCursor,
            hasMore: slot.hasMoreBlocks,
            olderPage: olderPage
        )
    }

    private func show(_ slot: PagedEventSlot<ClaudeHistoryEvent>, olderPage: Bool = false) {
        showDetail(
            rows: ConversationRowBuilder.buildClaudeRows(
                events: slot.events,
                recordedOnly: true,
                attachmentsAsNamesOnly: true
            ),
            timeline: [],
            subagents: nil,
            beforeCursor: slot.beforeCursor,
            hasMore: slot.hasMore,
            olderPage: olderPage
        )
    }

    private func show(_ slot: PagedEventSlot<ProviderHistoryEvent>, status: String?, olderPage: Bool = false) {
        showDetail(
            rows: ConversationRowBuilder.buildProviderRows(
                events: slot.events,
                providerLabel: "Antigravity",
                sessionRunning: status == "running",
                subagentsSupported: true
            ),
            timeline: slot.timeline ?? [],
            subagents: slot.subagents,
            beforeCursor: slot.beforeCursor,
            hasMore: slot.hasMore,
            olderPage: olderPage
        )
    }

    private func showDetail(
        rows nextRows: [ConversationRowItem],
        timeline: [TimelineEntry],
        subagents: SubagentCollection?,
        beforeCursor cursor: String?,
        hasMore: Bool,
        olderPage: Bool
    ) {
        if olderPage { coordinator.updateRowsPreservingAnchor(nextRows, preferAutoFollowBottom: false) }
        if currentDetailSubagents != subagents { currentDetailSubagents = subagents }
        if hasMoreOlder != hasMore { hasMoreOlder = hasMore }
        if beforeCursor != cursor { beforeCursor = cursor }
        if rows != nextRows { rows = nextRows }
        if timelineEntries != timeline { timelineEntries = timeline }
    }

    private func isCurrentSubagent(
        agentId: String,
        generation: UInt64,
        revision: UInt64,
        rootKey: String
    ) -> Bool {
        !Task.isCancelled
            && store.revision == revision
            && navigationGeneration == generation
            && rootSessionKey == rootKey
            && currentAgent?.agentId == agentId
    }

    private func makePollSignature(
        scopeKey: String,
        history: HistoryMetadata?,
        agent: SubagentActivity?,
        subagents: SubagentCollection? = nil,
        subagentUpdates: [String: SubagentActivity]? = nil
    ) -> SubagentPollSignature? {
        guard let h = history, !h.epoch.isEmpty, !h.revision.isEmpty, h.reset != true else { return nil }
        return SubagentPollSignature(
            scopeKey: scopeKey,
            epoch: h.epoch,
            revision: h.revision,
            agent: agent,
            subagents: subagents,
            subagentUpdates: subagentUpdates
        )
    }

    private func shouldSkipUnchangedPoll(_ candidate: SubagentPollSignature?) -> Bool {
        !rows.isEmpty && candidate != nil && candidate == lastPollSignature
    }

    private func updateCurrentFrameAgent(_ incoming: SubagentActivity) {
        guard !frameStack.isEmpty, case let .detail(existing) = frameStack[frameStack.count - 1],
              existing.agentId == incoming.agentId
        else { return }
        var merged = incoming
        if merged.delegation == nil {
            merged.delegation = existing.delegation
        }
        if merged != existing {
            frameStack[frameStack.count - 1] = .detail(merged)
        }
    }

    func fetchSubagentDetail(_ agent: SubagentActivity, generation: UInt64) async {
        guard let agentId = agent.agentId, !agentId.isEmpty else { return }
        let capturedRev = store.revision
        let capturedRoot = rootSessionKey
        guard isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot) else { return }
        if cachedConnection != capturedRev {
            cachedConnection = capturedRev
            subagentThreadStore.clearAll()
            subagentClaudeStore.clearAll()
            subagentProviderStore.clearAll()
        }
        if rows.isEmpty { loading = true }
        defer {
            if isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot), loading {
                loading = false
            }
        }
        let scopeKey = historyKey(agentId: agentId)
        do {
            if provider == .codex {
                let resp: SubagentDetailResponse = try await store.rpc(
                    "threads.subagentDetail",
                    args: RPCRequestEnvelope(request: SubagentDetailRequest(rootThreadId: capturedRoot, agentId: agentId, limit: 120))
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot) else { return }
                guard resp.rootThreadId == capturedRoot, resp.agent.agentId == agentId else {
                    throw AgentHubFFIError("子智能体关联已变化，请重新打开")
                }
                updateCurrentFrameAgent(resp.agent)
                let candidateSig = makePollSignature(
                    scopeKey: scopeKey,
                    history: resp.detail.history,
                    agent: resp.agent,
                    subagents: resp.detail.subagents,
                    subagentUpdates: resp.detail.subagentUpdates
                )
                if !shouldSkipUnchangedPoll(candidateSig) {
                    show(subagentThreadStore.applyDetail(resp.detail), agentName: resp.agent.name)
                    lastPollSignature = candidateSig
                }
            } else if provider == .claudeCode {
                struct ClaudeSubReq: Encodable {
                    let sessionKey: String
                    let agentId: String
                    let limit: Int
                }
                let detail: ClaudeSessionDetail = try await store.rpc(
                    "claude.detail",
                    args: ClaudeSubReq(sessionKey: capturedRoot, agentId: agentId, limit: 160)
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot) else { return }
                if let latestAgent = detail.agent {
                    updateCurrentFrameAgent(latestAgent)
                }
                let candidateSig = makePollSignature(
                    scopeKey: scopeKey,
                    history: detail.history,
                    agent: detail.agent ?? currentAgent
                )
                if !shouldSkipUnchangedPoll(candidateSig) {
                    let slot = subagentClaudeStore.applyHeadPoll(
                        key: scopeKey,
                        headEvents: detail.events,
                        history: detail.history,
                        totalEvents: detail.totalEvents,
                        beforeCursor: detail.beforeCursor,
                        hasMore: detail.hasMore,
                        timeline: detail.timeline
                    )
                    show(slot)
                    lastPollSignature = candidateSig
                }
            } else if provider == .antigravity {
                let detail: ProviderSessionDetail = try await store.rpc(
                    "antigravity.detail",
                    args: RPCRequestEnvelope(request: ProviderDetailRequest(sessionKey: capturedRoot, agentId: agentId, limit: 160))
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot) else { return }
                if let latestAgent = detail.agent {
                    guard latestAgent.agentId == agentId else {
                        throw AgentHubFFIError("子智能体关联已变化，请重新打开")
                    }
                    updateCurrentFrameAgent(latestAgent)
                }
                let candidateSig = makePollSignature(
                    scopeKey: scopeKey,
                    history: detail.history,
                    agent: detail.agent ?? currentAgent,
                    subagents: detail.subagents,
                    subagentUpdates: detail.subagentUpdates
                )
                if !shouldSkipUnchangedPoll(candidateSig) {
                    let slot = subagentProviderStore.applyHeadPoll(
                        key: scopeKey,
                        headEvents: detail.events,
                        history: detail.history,
                        totalEvents: detail.totalEvents,
                        beforeCursor: detail.beforeCursor,
                        hasMore: detail.hasMore,
                        timeline: detail.timeline,
                        subagents: detail.subagents,
                        subagentUpdates: detail.subagentUpdates
                    )
                    show(slot, status: detail.agent?.status ?? currentAgent?.status)
                    lastPollSignature = candidateSig
                }
            }
            if errorText != nil { errorText = nil }
        } catch {
            guard isCurrentSubagent(agentId: agentId, generation: generation, revision: capturedRev, rootKey: capturedRoot) else { return }
            errorText = error.localizedDescription
        }
    }

    func jumpToTimelineEntry(_ targetId: String) async {
        let reduceMotion = AccessibilityMotionObserver.shared.reduceMotion
        if coordinator.scrollToPositionKey(targetId, reduceMotion: reduceMotion) {
            return
        }
        let capturedGen = navigationGeneration
        let capturedRev = store.revision
        let capturedRoot = rootSessionKey
        guard let agent = currentAgent, let agentId = agent.agentId, !agentId.isEmpty else { return }
        loadOlderError = nil
        for _ in 0 ..< 30 {
            guard !Task.isCancelled,
                  hasMoreOlder,
                  beforeCursor != nil,
                  loadOlderError == nil,
                  isCurrentSubagent(agentId: agentId, generation: capturedGen, revision: capturedRev, rootKey: capturedRoot)
            else { break }
            let advanced = await loadSingleOlderSubagentPage(
                agentId: agentId,
                generation: capturedGen,
                revision: capturedRev,
                rootKey: capturedRoot,
                limitOverride: 240
            )
            if coordinator.scrollToPositionKey(targetId, reduceMotion: reduceMotion) {
                return
            }
            if !advanced { break }
        }
    }

    func loadOlderSubagentPageIfNeeded() async {
        let capturedGen = navigationGeneration
        let capturedRev = store.revision
        let capturedRoot = rootSessionKey
        guard hasMoreOlder, !loadingOlder, loadOlderError == nil, errorText == nil else { return }
        coordinator.markUpwardNavigationIntent()
        _ = await ConversationTableCoordinator.runBoundedOlderContinuationLoop(
            coordinator: { [weak self] in self?.coordinator },
            currentRowCount: { [weak self] in self?.rows.count ?? 0 },
            upgradeLimitOnSparseRows: true
        ) { [weak self] limitOverride in
            guard let self,
                  self.hasMoreOlder, !self.loadingOlder, self.loadOlderError == nil, self.errorText == nil,
                  let agent = self.currentAgent, let agentId = agent.agentId, !agentId.isEmpty,
                  self.isCurrentSubagent(agentId: agentId, generation: capturedGen, revision: capturedRev, rootKey: capturedRoot)
            else { return false }
            return await self.loadSingleOlderSubagentPage(
                agentId: agentId,
                generation: capturedGen,
                revision: capturedRev,
                rootKey: capturedRoot,
                limitOverride: limitOverride
            )
        }
    }

    private func loadSingleOlderSubagentPage(
        agentId: String,
        generation: UInt64,
        revision: UInt64,
        rootKey: String,
        limitOverride: Int?
    ) async -> Bool {
        guard isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey),
              hasMoreOlder, !loadingOlder, let cursor = beforeCursor
        else { return false }
        loadingOlder = true
        defer {
            if isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey) {
                loadingOlder = false
            }
        }
        let scopeKey = historyKey(agentId: agentId)

        do {
            if provider == .codex {
                let reqLimit = limitOverride ?? 120
                let resp: SubagentDetailResponse = try await store.rpc(
                    "threads.subagentDetail",
                    args: RPCRequestEnvelope(request: SubagentDetailRequest(rootThreadId: rootKey, agentId: agentId, limit: reqLimit, before: cursor))
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey),
                      beforeCursor == cursor
                else { return false }
                let page = ThreadBlockPage(
                    threadId: resp.detail.summary.id,
                    blocks: resp.detail.blocks,
                    totalBlocks: resp.detail.totalBlocks ?? resp.detail.blocks.count,
                    hasMoreBlocks: resp.detail.hasMoreBlocks ?? false,
                    beforeCursor: resp.detail.beforeCursor,
                    history: resp.detail.history
                )
                let slot = subagentThreadStore.applyBlockPage(page, expectedCursor: cursor)
                let advanced = !resp.detail.blocks.isEmpty && slot.beforeCursor != cursor
                show(slot, agentName: resp.agent.name, olderPage: true)
                if !advanced {
                    hasMoreOlder = false
                    beforeCursor = nil
                }
                return advanced || !resp.detail.blocks.isEmpty
            } else if provider == .claudeCode {
                let reqLimit = limitOverride ?? 160
                struct ClaudeSubReq: Encodable {
                    let sessionKey: String
                    let agentId: String
                    let limit: Int
                    let before: String
                }
                let page: ClaudeSessionDetail = try await store.rpc(
                    "claude.detail",
                    args: ClaudeSubReq(sessionKey: rootKey, agentId: agentId, limit: reqLimit, before: cursor)
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey),
                      beforeCursor == cursor
                else { return false }
                let slot = subagentClaudeStore.applyOlderPage(
                    key: scopeKey,
                    expectedCursor: cursor,
                    olderEvents: page.events,
                    history: page.history,
                    totalEvents: page.totalEvents,
                    beforeCursor: page.beforeCursor,
                    hasMore: page.hasMore
                )
                show(slot, olderPage: true)
                return !page.events.isEmpty && slot.beforeCursor != cursor
            } else if provider == .antigravity {
                let reqLimit = limitOverride ?? 160
                let page: ProviderSessionDetail = try await store.rpc(
                    "antigravity.detail",
                    args: RPCRequestEnvelope(request: ProviderDetailRequest(sessionKey: rootKey, agentId: agentId, limit: reqLimit, before: cursor))
                )
                guard isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey),
                      beforeCursor == cursor
                else { return false }
                if let latestAgent = page.agent, latestAgent.agentId == agentId {
                    updateCurrentFrameAgent(latestAgent)
                }
                let slot = subagentProviderStore.applyOlderPage(
                    key: scopeKey,
                    expectedCursor: cursor,
                    olderEvents: page.events,
                    history: page.history,
                    totalEvents: page.totalEvents,
                    beforeCursor: page.beforeCursor,
                    hasMore: page.hasMore,
                    subagentUpdates: page.subagentUpdates
                )
                show(slot, status: page.agent?.status ?? currentAgent?.status, olderPage: true)
                return !page.events.isEmpty && slot.beforeCursor != cursor
            }
            loadOlderError = nil
            return false
        } catch {
            guard isCurrentSubagent(agentId: agentId, generation: generation, revision: revision, rootKey: rootKey),
                  beforeCursor == cursor
            else { return false }
            loadOlderError = error.localizedDescription
            return false
        }
    }
}

// MARK: - <960pt Overlay Subagent Panel Tab Focus Trap & Trigger Focus Restoration

@MainActor
final class SubagentOverlayRootNSView: NSView {}

@MainActor
final class SubagentKeyTargetNSView: NSView {
    var isTargetEnabled: Bool = true
    var onActivate: (() -> Void)?
    var focusRingColor: NSColor = .controlAccentColor

    override var acceptsFirstResponder: Bool { isTargetEnabled }
    override var canBecomeKeyView: Bool { isTargetEnabled }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        // Opening the drawer with the mouse also lands here; as elsewhere on macOS, that draws no ring.
        if ok, ![.leftMouseDown, .leftMouseUp].contains(NSApp?.currentEvent?.type) {
            wantsLayer = true
            layer?.borderWidth = 1.5
            layer?.borderColor = focusRingColor.cgColor
        }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok { layer?.borderWidth = 0 }
        return ok
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        nil
    }

    override func keyDown(with event: NSEvent) {
        if isTargetEnabled && (event.keyCode == 36 || event.keyCode == 76 || event.keyCode == 49) {
            onActivate?()
            return
        }
        super.keyDown(with: event)
    }
}

/// Transparent keyboard target laid over a SwiftUI button; clicks pass through to the button itself.
private struct SubagentKeyTargetView: NSViewRepresentable {
    @Environment(\.agentHubPalette) private var palette
    var enabled: Bool = true
    var cornerRadius: CGFloat
    var onActivate: () -> Void

    func makeNSView(context: Context) -> SubagentKeyTargetNSView {
        let view = SubagentKeyTargetNSView(frame: .zero)
        view.wantsLayer = true
        return view
    }

    func updateNSView(_ nsView: SubagentKeyTargetNSView, context: Context) {
        nsView.isTargetEnabled = enabled
        nsView.onActivate = onActivate
        nsView.focusRingColor = palette.accent.nsColor
        nsView.layer?.cornerRadius = cornerRadius
    }
}

/// Dedicated AppKit container for `<960pt` modal SubagentPanelView so Tab focus never leaks into AppShellView.
struct SubagentOverlayFocusContainerView<Content: View>: NSViewRepresentable {
    let palette: DesignPalette
    @ViewBuilder let content: () -> Content

    init(palette: DesignPalette, @ViewBuilder content: @escaping () -> Content) {
        self.palette = palette
        self.content = content
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> SubagentOverlayRootNSView {
        let root = SubagentOverlayRootNSView(frame: .zero)
        let host = NSHostingView(rootView: AnyView(content().environment(\.agentHubPalette, palette)))
        host.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(host)
        NSLayoutConstraint.activate([
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            host.topAnchor.constraint(equalTo: root.topAnchor),
            host.bottomAnchor.constraint(equalTo: root.bottomAnchor),
        ])
        context.coordinator.hostingView = host
        ModalPresentationRegistry.shared.register(context.coordinator.modalToken, container: root)
        return root
    }

    func updateNSView(_ nsView: SubagentOverlayRootNSView, context: Context) {
        context.coordinator.hostingView?.rootView = AnyView(content().environment(\.agentHubPalette, palette))
        ModalPresentationRegistry.shared.register(context.coordinator.modalToken, container: nsView)
    }

    static func dismantleNSView(_ nsView: SubagentOverlayRootNSView, coordinator: Coordinator) {
        ModalPresentationRegistry.shared.unregister(coordinator.modalToken)
    }

    @MainActor
    final class Coordinator {
        let modalToken = UUID()
        var hostingView: NSHostingView<AnyView>?
    }
}

@MainActor
enum SubagentFocusTrapEngine {
    static func focusableViews(in root: NSView) -> [NSView] {
        var result: [NSView] = []
        func walk(_ view: NSView) {
            guard !view.isHidden, view.alphaValue > 0.01 else { return }
            if let keyTarget = view as? SubagentKeyTargetNSView {
                if keyTarget.isTargetEnabled, keyTarget.bounds.width > 1, keyTarget.bounds.height > 1 {
                    result.append(keyTarget)
                }
                return
            }
            if let control = view as? NSControl, !control.isEnabled {
                return
            }
            if !(view is NSScrollView),
               !(view is NSClipView),
               !(view is NSTableView),
               !(view is SubagentOverlayRootNSView),
               view.canBecomeKeyView || (view is NSButton) || (view is NSTextField) || (view is NSTextView)
            {
                if view.bounds.width > 1 && view.bounds.height > 1 {
                    result.append(view)
                }
            }
            for child in view.subviews {
                walk(child)
            }
        }
        walk(root)
        return result
    }

    static func nextFocusTarget(in root: NSView, current: NSResponder?, backward: Bool) -> NSView? {
        let candidates = focusableViews(in: root)
        guard !candidates.isEmpty else { return nil }
        guard let currentView = current as? NSView,
              let idx = candidates.firstIndex(where: { $0 === currentView || currentView.isDescendant(of: $0) })
        else {
            return backward ? candidates.last : candidates.first
        }
        let count: Int = candidates.count
        let backwardIdx: Int = (idx - 1 + count) % count
        let forwardIdx: Int = (idx + 1) % count
        let nextIdx: Int = backward ? backwardIdx : forwardIdx
        return candidates[nextIdx]
    }
}

private struct SubagentModalFocusTrapView: NSViewRepresentable {
    var restoreFocusResponder: NSResponder?
    var onEscape: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(restoreFocusResponder: restoreFocusResponder, onEscape: onEscape)
    }

    func makeNSView(context: Context) -> NSView {
        let v = NSView(frame: .zero)
        context.coordinator.attach(anchor: v)
        return v
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.onEscape = onEscape
        if let r = restoreFocusResponder, context.coordinator.savedResponder == nil {
            context.coordinator.savedResponder = r
        }
        context.coordinator.attach(anchor: nsView)
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.detachAndRestoreFocus()
    }

    @MainActor
    final class Coordinator {
        weak var savedResponder: NSResponder?
        weak var savedWindow: NSWindow?
        weak var anchorView: NSView?
        var onEscape: () -> Void
        private var keyMonitor: Any?
        private var didInitialFocus: Bool = false

        init(restoreFocusResponder: NSResponder?, onEscape: @escaping () -> Void) {
            self.savedResponder = restoreFocusResponder
            self.onEscape = onEscape
        }

        private func drawerContainerRoot() -> NSView? {
            var cur = anchorView?.superview
            var nearestHosting: NSView?
            while let v = cur {
                if v is SubagentOverlayRootNSView {
                    return v
                }
                if nearestHosting == nil, String(describing: type(of: v)).contains("HostingView") {
                    nearestHosting = v
                }
                cur = v.superview
            }
            return nearestHosting ?? anchorView?.superview
        }

        func attach(anchor: NSView) {
            anchorView = anchor
            DispatchQueue.main.async { [weak self] in
                guard let self, let win = self.anchorView?.window else { return }
                self.savedWindow = win
                if self.savedResponder == nil {
                    self.savedResponder = win.firstResponder
                }
                if !self.didInitialFocus, let root = self.drawerContainerRoot(),
                   let firstTarget = SubagentFocusTrapEngine.nextFocusTarget(in: root, current: nil, backward: false)
                {
                    self.didInitialFocus = true
                    win.makeFirstResponder(firstTarget)
                }
            }

            guard keyMonitor == nil else { return }
            keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self,
                      let win = self.anchorView?.window,
                      event.window === win
                else { return event }

                let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
                if event.keyCode == 53 && flags.isEmpty {
                    guard !AppInputCompositionGuard.responderHasMarkedText(win.firstResponder) else {
                        return event
                    }
                    self.onEscape()
                    return nil
                }
                if event.keyCode == 48 && flags.subtracting([.shift]).isEmpty {
                    if let root = self.drawerContainerRoot(),
                       let target = SubagentFocusTrapEngine.nextFocusTarget(
                           in: root,
                           current: win.firstResponder,
                           backward: flags.contains(.shift)
                       )
                    {
                        win.makeFirstResponder(target)
                        return nil
                    }
                }
                return event
            }
        }

        func detachAndRestoreFocus() {
            if let keyMonitor {
                NSEvent.removeMonitor(keyMonitor)
                self.keyMonitor = nil
            }
            let responder = savedResponder
            let win = savedWindow ?? anchorView?.window ?? (responder as? NSView)?.window
            DispatchQueue.main.async { [weak win, weak responder] in
                guard let win, let responder else { return }
                if let view = responder as? NSView, view.window !== win {
                    return
                }
                win.makeFirstResponder(responder)
            }
        }
    }
}
