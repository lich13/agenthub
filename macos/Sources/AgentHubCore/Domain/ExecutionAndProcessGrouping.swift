import Foundation

// MARK: - Conversation Block Classification & 60/3 Compaction

enum ConversationViewModel {
    private static let internalPrefixes: [String] = [
        "<environment_context>", "<permissions instructions>", "<app-context>",
        "<collaboration_mode>", "<skills_instructions>", "<plugins_instructions>",
        "<subagent_notification>", "<subagent_context>", "<codex_internal_context",
        "<goal_context>", "<additional_context>", "<user_instructions>",
        "<turn_aborted>", "<user_shell_command>",
        "<legacy_unified_exec_process_limit_warning>",
        "<legacy_apply_patch_exec_command_warning>",
        "<legacy_model_mismatch_warning>",
        "========= memory_summary begins =========",
    ]

    static func shouldAutoFollow(
        scrollTop: CGFloat,
        clientHeight: CGFloat,
        scrollHeight: CGFloat,
        threshold: CGFloat = 96
    ) -> Bool {
        scrollHeight - scrollTop - clientHeight <= threshold
    }

    static func isPlanBlock(_ block: MessageBlock) -> Bool {
        if block.role == "user" { return false }
        let k = block.kind.lowercased()
        let dk = block.displayKind?.lowercased() ?? ""
        return dk == "plan" || k.contains("plan") || (block.text?.contains("<proposed_plan>") == true)
    }

    static func isApprovalBlock(_ block: MessageBlock) -> Bool {
        let k = block.kind.lowercased()
        let dk = block.displayKind?.lowercased() ?? ""
        return dk == "approval" || k.contains("requestapproval") || k.contains("approval") || k.contains("permissions/request")
    }

    static func isQuestionBlock(_ block: MessageBlock) -> Bool {
        let k = block.kind.lowercased()
        let dk = block.displayKind?.lowercased() ?? ""
        return dk == "question"
            || k.contains("request_user_input")
            || k.contains("requestuserinput")
            || !block.questions.isEmpty
    }

    static func isQuestionResultBlock(_ block: MessageBlock) -> Bool {
        let k = block.kind.lowercased()
        let dk = block.displayKind?.lowercased() ?? ""
        return dk == "question_result"
            || k == "request_user_input_result"
            || !block.answers.isEmpty
    }

    static func isToolBlock(_ block: MessageBlock) -> Bool {
        let k = block.kind.lowercased()
        return block.role == "tool"
            || k.contains("tool")
            || k.contains("command")
            || k.contains("function_call")
            || k.contains("web_search")
    }

    static func historyCollapseKind(_ block: MessageBlock) -> String? {
        switch block.kind.lowercased() {
        case "chat_history_collapsed": "chat"
        case "tool_history_collapsed": "tool"
        case "action_history_collapsed": "action"
        default: nil
        }
    }

    static func isHistoryCollapsedBlock(_ block: MessageBlock) -> Bool {
        historyCollapseKind(block) != nil
    }

    static func shouldRenderConversationMessage(_ block: MessageBlock) -> Bool {
        let role = block.role
        let k = block.kind.lowercased()
        guard role == "assistant" || role == "user" else { return false }
        if !block.questions.isEmpty { return false }
        if k == "request_user_input" || k == "requestuserinput" { return false }
        if isToolBlock(block) || isPlanBlock(block) || isApprovalBlock(block) { return false }
        let rawText = block.text ?? ""
        let trimmedSub = rawText.drop(while: { $0.isWhitespace })
        let trimmedHead = String(trimmedSub.prefix(64)).lowercased()
        if role == "user" {
            if trimmedHead.hasPrefix("<user_shell_command>")
                || trimmedHead.hasPrefix("<turn_aborted>")
                || trimmedHead.hasPrefix("========= memory_summary begins =========")
            {
                return false
            }
            let attachments = block.userMessage?.attachments ?? []
            if attachments.isEmpty {
                let rawBody = block.userMessage?.text ?? rawText
                let (proj, segs) = UserContextEngine.projectAndSegmentUserMessage(rawBody, contextBlocks: block.userMessage?.contextBlocks)
                if proj.contextBlocks.isEmpty && segs.isEmpty {
                    return false
                }
            }
        } else if internalPrefixes.contains(where: { trimmedHead.hasPrefix($0) }) {
            return false
        }
        return k != "reasoning" && k != "agent_reasoning" && k != "session_meta"
    }

    static func shouldRenderConversationBlock(_ block: MessageBlock) -> Bool {
        if isApprovalBlock(block) { return false }
        if block.subagent != nil || isPlanBlock(block) || isQuestionBlock(block) || isQuestionResultBlock(block) {
            return true
        }
        return isToolBlock(block) || shouldRenderConversationMessage(block)
    }

    static func compactConversationBlocks(
        _ blocks: [MessageBlock],
        showAllHistory: Bool,
        maxChatMessages: Int = 60,
        maxActionBlocks: Int = 3,
        revealedBlockId: String? = nil
    ) -> [MessageBlock] {
        let renderable = blocks.filter(shouldRenderConversationBlock)
        if showAllHistory { return renderable }
        if renderable.contains(where: { historyCollapseKind($0) == "action" }) {
            return renderable
        }

        let actionIndices = renderable.enumerated().compactMap { index, b -> Int? in
            if b.id == revealedBlockId || isHistoryCollapsedBlock(b) { return nil }
            return (isPlanBlock(b) || isQuestionBlock(b) || isQuestionResultBlock(b)) ? index : nil
        }
        let actionCompacted = compactIndexed(
            renderable,
            indices: actionIndices,
            maxVisible: maxActionBlocks,
            id: "action-history-collapsed",
            kind: "action_history_collapsed",
            toolName: "action_history",
            label: "条历史计划/问题已折叠"
        )

        if actionCompacted.contains(where: { historyCollapseKind($0) == "chat" }) {
            return actionCompacted
        }
        let chatIndices = actionCompacted.enumerated().compactMap { index, b -> Int? in
            (b.id != revealedBlockId && b.phase != "commentary" && shouldRenderConversationMessage(b)) ? index : nil
        }
        return compactIndexed(
            actionCompacted,
            indices: chatIndices,
            maxVisible: maxChatMessages,
            id: "chat-history-collapsed",
            kind: "chat_history_collapsed",
            toolName: "chat_history",
            label: "条历史对话已折叠"
        )
    }

    private static func compactIndexed(
        _ blocks: [MessageBlock],
        indices: [Int],
        maxVisible: Int,
        id: String,
        kind: String,
        toolName: String,
        label: String
    ) -> [MessageBlock] {
        guard indices.count > maxVisible else { return blocks }
        let keep = Set(indices.suffix(maxVisible))
        let hide = Set(indices.dropLast(maxVisible))
        var compacted: [MessageBlock] = []
        var segmentIds: [String] = []
        var segmentHeadId: String?
        var inserted = false

        let flushSegment = {
            guard !segmentIds.isEmpty, let headId = segmentHeadId else { return }
            let count = segmentIds.count
            let summaryText = "\(count) \(label)"
            compacted.append(MessageBlock(
                id: inserted ? "\(id):\(headId)" : id,
                role: "tool",
                kind: kind,
                status: "completed",
                text: summaryText,
                summary: summaryText,
                truncated: false,
                toolName: toolName,
                collapsedIds: segmentIds
            ))
            inserted = true
            segmentIds = []
            segmentHeadId = nil
        }

        for (idx, block) in blocks.enumerated() {
            if hide.contains(idx) && !keep.contains(idx) {
                if segmentHeadId == nil { segmentHeadId = block.id }
                segmentIds.append(block.id)
            } else {
                flushSegment()
                compacted.append(block)
            }
        }
        flushSegment()
        return compacted
    }

    static func toolBlockDetailText(_ block: MessageBlock) -> String {
        var sections: [String] = []
        if let input = block.input?.trimmingCharacters(in: .whitespacesAndNewlines), !input.isEmpty {
            sections.append("输入\n\(input)")
        }
        let rawOut = block.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !rawOut.isEmpty {
            sections.append(sections.isEmpty ? rawOut : "输出\n\(rawOut)")
        }
        if block.truncated == true {
            sections.append("[输出已截断]")
        }
        return sections.isEmpty ? "暂无输出" : sections.joined(separator: "\n\n")
    }

    /// Plan and question states as readers see them; an unknown native value is left out rather than shown raw.
    static func nativeStatusLabel(_ status: String?) -> String {
        switch (status ?? "").lowercased().replacingOccurrences(of: "_", with: "") {
        case "completed", "succeeded", "success": "已完成"
        case "streaming", "running", "inprogress", "active": "进行中"
        case "pending": "待处理"
        case "failed", "error": "失败"
        case "interrupted", "cancelled", "canceled": "已中断"
        case "approved", "accepted": "已批准"
        case "rejected", "declined": "已拒绝"
        default: ""
        }
    }

    static func messageBlockText(_ block: MessageBlock) -> String {
        VisibleMarkdownEngine.visibleMarkdown(block.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "")
    }
}

// MARK: - Execution & Process Grouping

enum ExecutionStatus: String, Equatable, Sendable {
    case running
    case failed
    case completed
    case unknown

    var label: String {
        switch self {
        case .completed: "已完成"
        case .running: "运行中"
        case .failed: "失败"
        case .unknown: "未见结果"
        }
    }
}

struct ExecutionSection: Equatable, Sendable {
    var label: String
    var text: String

    init(label: String, text: String) {
        self.label = label
        self.text = text
    }
}

struct ExecutionCommand: Equatable, Sendable, Identifiable {
    var id: String
    var sourceIds: [String]
    var title: String
    var preview: String?
    var status: ExecutionStatus
    var instructionFile: Bool
    var sections: [ExecutionSection]

    init(
        id: String,
        sourceIds: [String],
        title: String,
        preview: String? = nil,
        status: ExecutionStatus,
        instructionFile: Bool = false,
        sections: [ExecutionSection] = []
    ) {
        self.id = id
        self.sourceIds = sourceIds
        self.title = title
        self.preview = preview
        self.status = status
        self.instructionFile = instructionFile
        self.sections = sections
    }

    /// Shown in the expanded box; the row height is measured from the same text.
    var detailText: String {
        let text = sections.map { $0.label.isEmpty ? $0.text : "\($0.label)\n\($0.text)" }.joined(separator: "\n\n")
        return text.isEmpty ? "暂无输出" : text
    }
}

struct ExecutionGroup: Equatable, Sendable, Identifiable {
    var id: String
    var mergedIds: [String]
    var commands: [ExecutionCommand]
    var kind: String // "command" | "tool"
    var provider: String
    var running: Bool
    var recordedOnly: Bool
    var failedCount: Int
    var turnId: String?

    var initiallyOpen: Bool {
        !commands.allSatisfy(\.instructionFile) && (running || failedCount > 0)
    }

    var stateAliases: [String] {
        ProcessGroupingEngine.uniqueStrings(
            mergedIds + commands.flatMap { cmd in
                ["group:\(cmd.id)"] + cmd.sourceIds.map { "group:\($0)" }
            }
        )
    }

    var summaryHeader: (label: String, icon: LucideIconName) {
        var kinds = Set<String>()
        for cmd in commands {
            let head = cmd.title.trimmingCharacters(in: .whitespacesAndNewlines)
                .components(separatedBy: .whitespaces).first?.lowercased() ?? ""
            let leaf = head.components(separatedBy: CharacterSet(charactersIn: "./:")).last ?? head
            if ["read", "read_file", "list", "list_files", "ls", "cat"].contains(leaf) {
                kinds.insert("read")
            } else if ["search", "search_query", "search_web", "grep", "glob", "find", "web_search", "ripgrep"].contains(leaf) {
                kinds.insert("search")
            } else if ["exec", "exec_command", "run_command", "execute", "bash", "shell", "terminal", "sleep", "js", "javascript", "python", "node"].contains(leaf) {
                kinds.insert("command")
            } else {
                kinds.insert("integration")
            }
        }
        var words: [String] = []
        if kinds.contains("read") { words.append("读取文件") }
        if kinds.contains("search") { words.append("搜索内容") }
        if kinds.contains("command") { words.append("运行命令") }
        if kinds.contains("integration") { words.append("调用工具") }
        let prefix: String = if recordedOnly {
            ""
        } else if kinds.contains("integration") {
            "\(running ? "正在使用" : "已使用") \(provider) 集成"
        } else {
            running ? "正在" : "已"
        }
        let icon: LucideIconName = if kinds.contains("integration") {
            .blocks
        } else if kinds.contains("command") {
            .terminal
        } else if kinds.contains("search") {
            .search
        } else {
            .bookOpen
        }
        return ("\(prefix)\(words.joined(separator: "、"))", icon)
    }
}

enum ExecutionRenderItem<T: Equatable & Sendable>: Equatable, Sendable {
    case item(item: T, key: String, sourceIds: [String])
    case group(ExecutionGroup)
}

enum ExecutionGroupingEngine {
    private static let runningSet: Set<String> = ["pending", "running", "in_progress", "inprogress", "active", "generating"]
    private static let failedSet: Set<String> = ["failed", "error", "cancelled", "canceled", "rejected"]
    private static let commandNames: Set<String> = [
        "exec", "exec_command", "run_command", "run_terminal_command", "sleep", "js", "javascript",
        "bash", "bash_execution", "bashexecution", "shell", "terminal", "python", "node",
        "execute", "command_execution", "commandexecution",
    ]

    static func executionStatus(_ raw: String?) -> ExecutionStatus {
        let s = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        if runningSet.contains(s) { return .running }
        if failedSet.contains(s) { return .failed }
        return .completed
    }

    static func isCommandText(_ raw: String?) -> Bool {
        let leaf = normalizedCommandLeaf(raw)
        return commandNames.contains(leaf)
    }

    static func activityFingerprint(_ value: String) -> String {
        let ns = value as NSString
        var hash: UInt32 = 2_166_136_261
        for i in 0 ..< ns.length {
            hash ^= UInt32(ns.character(at: i))
            hash = hash &* 16_777_619
        }
        return String(hash, radix: 36)
    }

    private static func normalizedCommandLeaf(_ raw: String?) -> String {
        guard let raw else { return "" }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let head = trimmed.components(separatedBy: CharacterSet(charactersIn: " \t\n`(")).first ?? ""
        return head.replacingOccurrences(of: "__", with: "/")
            .components(separatedBy: CharacterSet(charactersIn: "./:")).last ?? ""
    }

    private static func commandTitle(_ values: [String?]) -> String {
        for v in values {
            let leaf = normalizedCommandLeaf(v)
            guard commandNames.contains(leaf) else { continue }
            if leaf == "bashexecution" || leaf == "bash_execution" { return "bash" }
            if leaf == "commandexecution" || leaf == "command_execution" { return "execute" }
            if leaf == "run_terminal_command" || leaf == "run_command" { return "exec" }
            return leaf
        }
        for v in values {
            if let t = v?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty {
                return t.components(separatedBy: .whitespaces).first ?? "命令"
            }
        }
        return "命令"
    }

    private static let maxPreviewCacheEntries = 512
    private static let previewCacheLock = NSLock()
    nonisolated(unsafe) private static var previewCache = BoundedLRUCache<String, String>(
        maxEntries: maxPreviewCacheEntries,
        maxBytes: 2 * 1024 * 1024
    )

    private static func singleSourcePreview(_ source: String) -> String? {
        let trimmedSource = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedSource.isEmpty else { return nil }
        let cacheable = trimmedSource.utf8.count <= 16_384
        if cacheable {
            previewCacheLock.lock()
            if let hit = previewCache.value(forKey: trimmedSource) {
                previewCacheLock.unlock()
                return hit.isEmpty ? nil : hit
            }
            previewCacheLock.unlock()
        }

        var text = source
        if trimmedSource.hasPrefix("{"),
           trimmedSource.utf8.count <= 65_536,
           let data = trimmedSource.data(using: .utf8),
           let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        {
            for key in ["cmd", "command", "title", "path", "file_path", "query", "code"] {
                if let val = json[key] as? String, !val.isEmpty {
                    text = val
                    break
                }
            }
        }
        let rawCleaned = VisibleMarkdownEngine.visibleMarkdown(text)
        var cleaned = ""
        cleaned.reserveCapacity(min(rawCleaned.count, 256))
        var pendingSpace = false
        for ch in rawCleaned {
            if ch.isWhitespace {
                if !cleaned.isEmpty {
                    pendingSpace = true
                }
            } else {
                if pendingSpace {
                    cleaned.append(" ")
                    pendingSpace = false
                }
                cleaned.append(ch)
            }
        }
        let result: String? = if !cleaned.isEmpty {
            (cleaned as NSString).length > 180 ? "\((cleaned as NSString).substring(to: 180))…" : cleaned
        } else {
            nil
        }

        if cacheable {
            let stored = result ?? ""
            let cost = trimmedSource.utf8.count + stored.utf8.count + 32
            previewCacheLock.lock()
            previewCache.setValue(stored, forKey: trimmedSource, cost: cost)
            previewCacheLock.unlock()
        }
        return result
    }

    private static func activityPreview(_ sources: [String?]) -> String? {
        for source in sources {
            guard let source else { continue }
            if let preview = singleSourcePreview(source) {
                return preview
            }
        }
        return nil
    }

    private struct ActivityInput<T> {
        var item: T
        var key: String
        var sourceIds: [String]
        var callId: String?
        var turnId: String?
        var tool: Bool
        var command: Bool
        var instructionFile: Bool
        var title: String
        var preview: String?
        var phase: String // "call" | "result" | "update"
        var status: String?
        var sections: [ExecutionSection]
    }

    private enum FlatActivityEntry<T> {
        case item(item: T, key: String, sourceIds: [String])
        case command(index: Int, isCommand: Bool, newTurn: Bool, turnId: String?)
    }

    private static func groupActivities<T: Equatable & Sendable>(
        _ activities: [ActivityInput<T>],
        provider: String,
        recordedOnly: Bool = false
    ) -> [ExecutionRenderItem<T>] {
        var flatEntries: [FlatActivityEntry<T>] = []
        var commandsPool: [ExecutionCommand] = []
        var pendingByCallId: [String: Int] = [:]
        var occurrences: [String: Int] = [:]
        var turn: String?

        for act in activities {
            let occ = occurrences[act.key, default: 0]
            occurrences[act.key] = occ + 1
            let key = "\(act.key):\(occ)"
            let newTurn = (act.turnId != nil && turn != nil && act.turnId != turn)
            if newTurn { pendingByCallId.removeAll() }
            if let t = act.turnId { turn = t }

            if act.tool, let cid = act.callId, act.phase != "call", let prevIdx = pendingByCallId[cid] {
                commandsPool[prevIdx].instructionFile = commandsPool[prevIdx].instructionFile || act.instructionFile
                if act.status != nil || act.phase == "result" {
                    commandsPool[prevIdx].status = executionStatus(act.status)
                }
                for sec in act.sections where !commandsPool[prevIdx].sections.contains(sec) {
                    commandsPool[prevIdx].sections.append(sec)
                }
                for sid in act.sourceIds where !commandsPool[prevIdx].sourceIds.contains(sid) {
                    commandsPool[prevIdx].sourceIds.append(sid)
                }
                if act.phase == "result" { pendingByCallId.removeValue(forKey: cid) }
                continue
            }

            if !act.tool {
                flatEntries.append(.item(item: act.item, key: key, sourceIds: act.sourceIds))
                continue
            }

            var status: ExecutionStatus = if act.status != nil {
                executionStatus(act.status)
            } else {
                act.phase == "call" ? .running : .completed
            }
            if recordedOnly && status == .running {
                status = .unknown
            }
            let cmdIdx = commandsPool.count
            commandsPool.append(ExecutionCommand(
                id: key,
                sourceIds: act.sourceIds,
                title: act.title,
                preview: act.preview,
                status: status,
                instructionFile: act.instructionFile,
                sections: act.sections
            ))
            if let cid = act.callId, !cid.isEmpty {
                pendingByCallId[cid] = cmdIdx
            }
            flatEntries.append(.command(index: cmdIdx, isCommand: act.command, newTurn: newTurn, turnId: act.turnId ?? turn))
        }

        var output: [ExecutionRenderItem<T>] = []
        var pendingGroup: ExecutionGroup?
        for entry in flatEntries {
            switch entry {
            case let .item(item, key, sourceIds):
                if let g = pendingGroup {
                    pendingGroup = nil
                    output.append(.group(g))
                }
                output.append(.item(item: item, key: key, sourceIds: sourceIds))
            case let .command(idx, isCommand, newTurn, turnId):
                let cmd = commandsPool[idx]
                if !newTurn, var activeGroup = pendingGroup {
                    pendingGroup = nil
                    activeGroup.commands.append(cmd)
                    if !isCommand { activeGroup.kind = "tool" }
                    if activeGroup.turnId == nil { activeGroup.turnId = turnId }
                    if cmd.status == .running { activeGroup.running = true }
                    if cmd.status == .failed { activeGroup.failedCount += 1 }
                    pendingGroup = activeGroup
                } else {
                    if let g = pendingGroup {
                        pendingGroup = nil
                        output.append(.group(g))
                    }
                    pendingGroup = ExecutionGroup(
                        id: "group:\(cmd.id)",
                        mergedIds: [],
                        commands: [cmd],
                        kind: isCommand ? "command" : "tool",
                        provider: provider,
                        running: cmd.status == .running,
                        recordedOnly: recordedOnly,
                        failedCount: cmd.status == .failed ? 1 : 0,
                        turnId: turnId
                    )
                }
            }
        }
        if let g = pendingGroup {
            pendingGroup = nil
            output.append(.group(g))
        }
        return output
    }

    static func groupCodexBlocks(_ blocks: [MessageBlock]) -> [ExecutionRenderItem<MessageBlock>] {
        let inputs = blocks.map { block -> ActivityInput<MessageBlock> in
            let key = "codex:\(block.turnId ?? ""):\(block.callId ?? block.itemId ?? "event"):\(block.id)"
            let sourceIds = [block.id, block.callId, block.itemId].compactMap { $0 }.filter { !$0.isEmpty }
            let isTool = block.subagent == nil
                && ConversationViewModel.isToolBlock(block)
                && !ConversationViewModel.isHistoryCollapsedBlock(block)
                && !ConversationViewModel.isPlanBlock(block)
                && !ConversationViewModel.isQuestionBlock(block)
                && !ConversationViewModel.isQuestionResultBlock(block)
            guard isTool else {
                return ActivityInput(
                    item: block,
                    key: key,
                    sourceIds: sourceIds,
                    callId: block.callId,
                    turnId: block.turnId,
                    tool: false,
                    command: false,
                    instructionFile: false,
                    title: "",
                    preview: nil,
                    phase: "call",
                    status: block.status,
                    sections: []
                )
            }
            let kLower = block.kind.lowercased()
            let isResult = kLower.contains("output") || kLower.contains("result")
            let detail = ConversationViewModel.toolBlockDetailText(block)
            return ActivityInput(
                item: block,
                key: key,
                sourceIds: sourceIds,
                callId: block.callId,
                turnId: block.turnId,
                tool: true,
                command: isCommandText(block.toolName) || isCommandText(block.kind),
                instructionFile: VisibleMarkdownEngine.isInstructionFileActivity([block.toolName, block.input, block.summary, detail]),
                title: commandTitle([block.toolName, block.kind]),
                preview: activityPreview([block.input]),
                phase: isResult ? "result" : "call",
                status: block.status,
                sections: [ExecutionSection(label: isResult ? "结果" : "命令详情", text: detail)]
            )
        }
        return groupActivities(inputs, provider: "Codex")
    }

    static func groupClaudeEvents(_ events: [ClaudeHistoryEvent], recordedOnly: Bool = false) -> [ExecutionRenderItem<ClaudeHistoryEvent>] {
        let inputs = events.map { ev -> ActivityInput<ClaudeHistoryEvent> in
            let isTool = (ev.kind == "tool_call" || ev.kind == "tool_result")
            guard isTool else {
                return ActivityInput(
                    item: ev,
                    key: "claude:\(ev.id)",
                    sourceIds: [ev.id],
                    callId: ev.callId,
                    turnId: ev.turnId,
                    tool: false,
                    command: false,
                    instructionFile: false,
                    title: "",
                    preview: nil,
                    phase: "call",
                    status: ev.status,
                    sections: []
                )
            }
            var secs: [ExecutionSection] = []
            if let d = ev.detail, !d.isEmpty { secs.append(ExecutionSection(label: "调用参数", text: d)) }
            if let r = ev.result, !r.isEmpty { secs.append(ExecutionSection(label: "结果", text: r)) }
            return ActivityInput(
                item: ev,
                key: "claude:\(ev.id)",
                sourceIds: [ev.id],
                callId: ev.callId,
                turnId: ev.turnId,
                tool: true,
                command: isCommandText(ev.role) || isCommandText(ev.text),
                instructionFile: VisibleMarkdownEngine.isInstructionFileActivity([ev.role, ev.text, ev.detail, ev.result]),
                title: ev.role ?? ev.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "工具活动",
                preview: activityPreview([ev.detail]),
                phase: ev.kind == "tool_result" ? "result" : "call",
                status: ev.status,
                sections: secs
            )
        }
        return groupActivities(inputs, provider: "Claude Code", recordedOnly: recordedOnly)
    }

    static func groupGrokEvents(_ events: [GrokHistoryEvent]) -> [ExecutionRenderItem<GrokHistoryEvent>] {
        let inputs = events.enumerated().map { index, ev -> ActivityInput<GrokHistoryEvent> in
            let isTool = ev.kind.hasPrefix("tool_")
            let rawToolBody: String = isTool ? (ev.text ?? ev.detail ?? "") : ""
            let fp = activityFingerprint(rawToolBody)
            let fallbackId = "\(ev.timestamp ?? ""):\(ev.kind):\(fp)"
            let primaryId: String = ev.id ?? ev.userMessage?.id ?? ev.callId ?? fallbackId
            let key = "grok:\(primaryId)"
            let hasStableId = (ev.id?.isEmpty == false) || (ev.callId?.isEmpty == false)
            let sourceIds = [ev.id, hasStableId ? nil : "event:\(index)", ev.callId].compactMap { $0 }.filter { !$0.isEmpty }
            guard isTool else {
                return ActivityInput(
                    item: ev,
                    key: key,
                    sourceIds: sourceIds,
                    callId: ev.callId,
                    turnId: nil,
                    tool: false,
                    command: false,
                    instructionFile: false,
                    title: "",
                    preview: nil,
                    phase: "call",
                    status: ev.status,
                    sections: []
                )
            }
            let cmd = isCommandText(ev.method) || isCommandText(ev.text)
            let title = cmd ? commandTitle([ev.method, ev.text]) : (ev.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "工具活动")
            var secs: [ExecutionSection] = []
            if cmd, let t = ev.text, !t.isEmpty, t != title {
                secs.append(ExecutionSection(label: "命令", text: t))
            }
            if let d = ev.detail, !d.isEmpty {
                secs.append(ExecutionSection(label: cmd ? "命令详情" : "工具详情", text: d))
            }
            return ActivityInput(
                item: ev,
                key: key,
                sourceIds: sourceIds,
                callId: ev.callId,
                turnId: nil,
                tool: true,
                command: cmd,
                instructionFile: VisibleMarkdownEngine.isInstructionFileActivity([ev.method, ev.text, ev.detail]),
                title: title.isEmpty ? "工具活动" : title,
                preview: activityPreview([ev.kind == "tool_call" ? ev.detail : nil, (cmd && ev.text != title) ? ev.text : nil]),
                phase: ev.kind == "tool_call" ? "call" : (ev.kind == "tool_result" ? "result" : "update"),
                status: ev.status,
                sections: secs
            )
        }
        return groupActivities(inputs, provider: "Grok")
    }

    static func groupProviderEvents(
        _ events: [ProviderHistoryEvent],
        provider: String,
        recordedOnly: Bool = false
    ) -> [ExecutionRenderItem<ProviderHistoryEvent>] {
        let prefix = SessionProvider.providerRowKeyPrefix(forLabel: provider)
        let inputs = events.map { ev -> ActivityInput<ProviderHistoryEvent> in
            let isTool = ev.subagent == nil && (ev.kind == "tool_call" || ev.kind == "tool_result")
            let key = "\(prefix):\(ev.id)"
            let sourceIds = [ev.id, ev.callId].compactMap { $0 }.filter { !$0.isEmpty }
            guard isTool else {
                return ActivityInput(
                    item: ev,
                    key: key,
                    sourceIds: sourceIds,
                    callId: ev.callId,
                    turnId: ev.turnId,
                    tool: false,
                    command: false,
                    instructionFile: false,
                    title: "",
                    preview: nil,
                    phase: "call",
                    status: ev.status,
                    sections: []
                )
            }
            var secs: [ExecutionSection] = []
            if let d = ev.detail, !d.isEmpty { secs.append(ExecutionSection(label: "调用参数", text: d)) }
            if let r = ev.result, !r.isEmpty { secs.append(ExecutionSection(label: "结果", text: r)) }
            let title = isCommandText(ev.role)
                ? commandTitle([ev.role, ev.text])
                : (ev.role ?? ev.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "工具活动")
            return ActivityInput(
                item: ev,
                key: key,
                sourceIds: sourceIds,
                callId: ev.callId,
                turnId: ev.turnId,
                tool: true,
                command: isCommandText(ev.role) || isCommandText(ev.text),
                instructionFile: VisibleMarkdownEngine.isInstructionFileActivity([ev.role, ev.text, ev.detail, ev.result]),
                title: title.isEmpty ? "工具活动" : title,
                preview: activityPreview([ev.detail, (ev.text != ev.role) ? ev.text : nil]),
                phase: ev.kind == "tool_result" ? "result" : "call",
                status: ev.status,
                sections: secs
            )
        }
        return groupActivities(inputs, provider: provider, recordedOnly: recordedOnly)
    }
}

// MARK: - Unified Process Folding

enum ProcessStep: Equatable, Sendable {
    case thinking(id: String, sourceIds: [String], text: String, running: Bool, turnId: String?)
    case execution(group: ExecutionGroup, turnId: String?)
    case detail(id: String, sourceIds: [String], title: String, detail: String, running: Bool, failed: Bool, turnId: String?)

    var anchorId: String {
        switch self {
        case let .thinking(id, _, _, _, _): id
        case let .execution(group, _): group.id
        case let .detail(id, _, _, _, _, _, _): id
        }
    }

    var stepTurnId: String? {
        switch self {
        case let .thinking(_, _, _, _, turnId): turnId
        case let .execution(group, turnId): turnId ?? group.turnId
        case let .detail(_, _, _, _, _, _, turnId): turnId
        }
    }
}

struct UnifiedProcessGroup: Equatable, Sendable, Identifiable {
    var id: String
    var stateKey: String
    var stateAliases: [String]
    var timelineAliases: [String]
    var sourceIds: [String]
    var steps: [ProcessStep]
    var thoughtCount: Int
    var toolCount: Int
    var failedCount: Int
    var nonInstructionFailedCount: Int
    var running: Bool

    var initiallyOpen: Bool {
        nonInstructionFailedCount > 0 && thoughtCount == 0
    }

    var summaryText: (primary: String, meta: String?) {
        ProcessGroupingEngine.processGroupSummaryText(self)
    }

    var iconName: LucideIconName {
        thoughtCount > 0 ? (toolCount > 0 ? .sparkles : .brain) : .terminal
    }
}

enum ProcessFoldItem<T: Equatable & Sendable>: Equatable, Sendable {
    case passthrough(T)
    case execution(ExecutionGroup)
    case process(UnifiedProcessGroup)
}

enum ProcessClassifyResult: Equatable, Sendable {
    case step(ProcessStep)
    case skip
    case passthrough
}

enum ProcessGroupingEngine {
    static func uniqueStrings(_ values: [String]) -> [String] {
        var seen = Set<String>()
        var out: [String] = []
        for value in values where !value.isEmpty && seen.insert(value).inserted {
            out.append(value)
        }
        return out
    }

    static func buildUnifiedProcessGroup(prefix: String, steps: [ProcessStep]) -> UnifiedProcessGroup {
        var thoughtCount = 0
        var toolCount = 0
        var failedCount = 0
        var nonInstructionFailedCount = 0
        var running = false
        var rawSourceIds: [String] = []
        var rawTimelineAliases: [String] = []
        var rawStateAliases: [String] = []

        for step in steps {
            rawStateAliases.append("\(prefix):process:\(step.anchorId)")
            switch step {
            case let .thinking(id, sourceIds, _, stepRunning, _):
                thoughtCount += 1
                if stepRunning { running = true }
                rawSourceIds.append(id)
                rawSourceIds.append(contentsOf: sourceIds)
                rawTimelineAliases.append(id)
                rawTimelineAliases.append(contentsOf: sourceIds)
                rawStateAliases.append("\(prefix):process:\(id)")
                rawStateAliases.append(contentsOf: sourceIds.map { "\(prefix):process:\($0)" })
            case let .execution(group, _):
                toolCount += group.commands.count
                failedCount += group.failedCount
                nonInstructionFailedCount += group.commands.filter { !$0.instructionFile && $0.status == .failed }.count
                if group.running { running = true }
                rawStateAliases.append(group.id)
                rawStateAliases.append(contentsOf: group.stateAliases)
                rawTimelineAliases.append(group.id)
                rawTimelineAliases.append(contentsOf: group.stateAliases)
                for cmd in group.commands {
                    rawSourceIds.append(cmd.id)
                    rawSourceIds.append(contentsOf: cmd.sourceIds)
                    rawTimelineAliases.append(cmd.id)
                    rawTimelineAliases.append(contentsOf: cmd.sourceIds)
                    rawStateAliases.append(contentsOf: cmd.sourceIds.map { "\(prefix):process:\($0)" })
                }
            case let .detail(id, sourceIds, _, _, stepRunning, stepFailed, _):
                toolCount += 1
                if stepFailed {
                    failedCount += 1
                    nonInstructionFailedCount += 1
                }
                if stepRunning { running = true }
                rawSourceIds.append(id)
                rawSourceIds.append(contentsOf: sourceIds)
                rawTimelineAliases.append(id)
                rawTimelineAliases.append(contentsOf: sourceIds)
                rawStateAliases.append("\(prefix):process:\(id)")
                rawStateAliases.append(contentsOf: sourceIds.map { "\(prefix):process:\($0)" })
            }
        }

        let anchorId = steps.first?.anchorId ?? "empty"
        let id = "\(prefix):process:\(anchorId)"
        return UnifiedProcessGroup(
            id: id,
            stateKey: id,
            stateAliases: uniqueStrings(rawStateAliases),
            timelineAliases: uniqueStrings(rawTimelineAliases + rawStateAliases),
            sourceIds: uniqueStrings(rawSourceIds),
            steps: steps,
            thoughtCount: thoughtCount,
            toolCount: toolCount,
            failedCount: failedCount,
            nonInstructionFailedCount: nonInstructionFailedCount,
            running: running
        )
    }

    static func foldProcessSequence<T: Equatable & Sendable>(
        prefix: String,
        items: [T],
        classify: (T) -> ProcessClassifyResult
    ) -> [ProcessFoldItem<T>] {
        foldProcessSequenceIndexed(prefix: prefix, items: items) { _, item in classify(item) }
    }

    static func foldProcessSequenceIndexed<T: Equatable & Sendable>(
        prefix: String,
        items: [T],
        classify: (Int, T) -> ProcessClassifyResult
    ) -> [ProcessFoldItem<T>] {
        var output: [ProcessFoldItem<T>] = []
        var pending: [ProcessStep] = []
        var activeTurnId: String?

        let flush = {
            guard !pending.isEmpty else { return }
            if pending.count == 1, case let .execution(group, _) = pending[0] {
                output.append(.execution(group))
            } else {
                output.append(.process(buildUnifiedProcessGroup(prefix: prefix, steps: pending)))
            }
            pending = []
            activeTurnId = nil
        }

        for (index, item) in items.enumerated() {
            switch classify(index, item) {
            case .skip:
                continue
            case let .step(step):
                let stepTurnId = step.stepTurnId
                if let stepTurnId, !stepTurnId.isEmpty, let activeTurnId, !activeTurnId.isEmpty, stepTurnId != activeTurnId {
                    flush()
                }
                if let stepTurnId, !stepTurnId.isEmpty {
                    activeTurnId = stepTurnId
                }
                pending.append(step)
            case .passthrough:
                flush()
                output.append(.passthrough(item))
            }
        }
        flush()
        return output
    }

    static func thinkingStepFromText(
        id: String,
        sourceIds: [String],
        rawText: String?,
        running: Bool = false,
        turnId: String? = nil
    ) -> ProcessClassifyResult {
        let cleaned = VisibleMarkdownEngine.visibleMarkdown(rawText ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return .skip }
        return .step(.thinking(
            id: id,
            sourceIds: uniqueStrings([id] + sourceIds),
            text: rawText ?? "",
            running: running,
            turnId: turnId
        ))
    }

    static func processGroupSummaryText(_ group: UnifiedProcessGroup) -> (primary: String, meta: String?) {
        if group.running {
            if group.thoughtCount > 0 && group.toolCount > 0 {
                return ("正在思考与执行", "\(group.toolCount) 项操作")
            }
            if group.thoughtCount > 0 {
                return ("正在思考…", group.thoughtCount > 1 ? "\(group.thoughtCount) 段推理" : nil)
            }
            return ("正在执行", "\(group.toolCount) 项操作")
        }
        if group.thoughtCount > 0 && group.toolCount > 0 {
            return ("已思考", "\(group.toolCount) 项操作")
        }
        if group.thoughtCount > 0 {
            return ("已思考", group.thoughtCount > 1 ? "\(group.thoughtCount) 段推理" : nil)
        }
        return ("已执行操作", "\(group.toolCount) 项操作")
    }
}

// MARK: - Claude Turn & Metadata Process Grouping

struct ClaudeMetadataGroup: Equatable, Sendable, Identifiable {
    var id: String
    var sourceIds: [String]
    var label: String
    var entries: [ExecutionRenderItem<ClaudeHistoryEvent>]

    var renderItems: [ClaudeEventRenderItem] {
        entries.map { entry in
            switch entry {
            case let .item(it, key, sids): .item(item: it, key: key, sourceIds: sids)
            case let .group(g): .group(g)
            }
        }
    }
}

enum ClaudeEventRenderItem: Equatable, Sendable {
    case item(item: ClaudeHistoryEvent, key: String, sourceIds: [String])
    case group(ExecutionGroup)
    case metadata(ClaudeMetadataGroup)
}

struct ClaudeProcessGroup: Equatable, Sendable, Identifiable {
    var id: String
    var stateKey: String
    var turnId: String
    var sourceIds: [String]
    var entries: [ClaudeEventRenderItem]
    var segmentCount: Int
    var toolCount: Int
    var failedCount: Int
    var running: Bool
    var completed: Bool
    var recordedOnly: Bool
    var needsReply: Bool
    var needsPermission: Bool
    var hasPermission: Bool

    var iconName: LucideIconName {
        segmentCount > 0 && toolCount > 0 ? .sparkles : .brain
    }

    var labelText: String {
        if recordedOnly { return "工作记录" }
        if running {
            if segmentCount > 0 && toolCount > 0 { return "正在思考与执行" }
            if segmentCount > 0 { return "正在思考…" }
            return "正在执行"
        }
        return segmentCount > 0 ? "已思考" : "过程"
    }

    var metaText: String? {
        if toolCount > 0 { return "\(toolCount) 项工具" }
        if segmentCount > 1 { return "\(segmentCount) 段" }
        return nil
    }

    var wrapsThinkingDisclosures: Bool {
        if toolCount > 0 { return true }
        var thoughtLikeCount = 0
        for entry in entries {
            if case let .item(ev, _, _) = entry,
               ClaudeProcessGroupingEngine.isThoughtOrCommentary(ev),
               !VisibleMarkdownEngine.visibleMarkdown(ev.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            {
                thoughtLikeCount += 1
                if thoughtLikeCount > 1 { return true }
            }
        }
        return false
    }
}

enum ClaudeRenderItem: Equatable, Sendable {
    case item(item: ClaudeHistoryEvent, key: String, sourceIds: [String])
    case group(ExecutionGroup)
    case metadata(ClaudeMetadataGroup)
    case process(ClaudeProcessGroup)
}

enum ClaudeProcessGroupingEngine {
    // "unknown" is the reader's compatibility notice for unrecognized records; like other metadata it must not split tool groups.
    private static let metadataKinds: Set<String> = [
        "file-history-snapshot", "file-history-delta", "queue-operation",
        "cost-state", "atis-latch", "attachment", "compaction", "branch_summary",
        "unknown",
    ]
    private static let automaticRoles: Set<String> = [
        "native_context", "local_command", "task_notification",
        "turn_duration", "away_summary", "stop_hook_summary",
    ]
    private static let processKinds: Set<String> = [
        "thinking", "tool_call", "tool_result", "tool_reference",
        "failure", "permission_request", "permission_response",
        "file-history-snapshot", "file-history-delta", "queue-operation",
        "cost-state", "atis-latch", "attachment", "unknown",
    ]

    static func isAutomatic(_ event: ClaudeHistoryEvent) -> Bool {
        metadataKinds.contains(event.kind) || (event.kind == "system" && automaticRoles.contains(event.role ?? ""))
    }

    static func isThoughtOrCommentary(_ event: ClaudeHistoryEvent) -> Bool {
        event.kind == "thinking" || (event.kind == "assistant_message" && event.assistantPhase == "intermediate")
    }

    static func isProcess(_ event: ClaudeHistoryEvent) -> Bool {
        processKinds.contains(event.kind)
            || isThoughtOrCommentary(event)
            || (event.kind == "system" && (automaticRoles.contains(event.role ?? "") || event.role == "api_error"))
    }

    static func foldAutomatic(_ entries: [ExecutionRenderItem<ClaudeHistoryEvent>]) -> [ClaudeEventRenderItem] {
        var result: [ClaudeEventRenderItem] = []
        var pending: [(item: ClaudeHistoryEvent, key: String, sourceIds: [String])] = []

        let flush = {
            guard !pending.isEmpty else { return }
            let sourceIds = pending.flatMap(\.sourceIds)
            let label: String = if pending.allSatisfy({ $0.item.kind == "compaction" || $0.item.kind == "branch_summary" }) {
                "压缩摘要"
            } else if pending.allSatisfy({ $0.item.role == "native_context" }) {
                "上下文"
            } else {
                "系统活动"
            }
            let firstId = sourceIds.first ?? "meta"
            let wrapped = pending.map { ExecutionRenderItem.item(item: $0.item, key: $0.key, sourceIds: $0.sourceIds) }
            result.append(.metadata(ClaudeMetadataGroup(
                id: "claude-metadata:\(firstId)",
                sourceIds: sourceIds,
                label: label,
                entries: wrapped
            )))
            pending = []
        }

        for entry in entries {
            if case let .item(item, key, sourceIds) = entry, isAutomatic(item) {
                pending.append((item, key, sourceIds))
                continue
            }
            if case let .group(group) = entry,
               !pending.isEmpty,
               pending.allSatisfy({ $0.item.kind != "compaction" && $0.item.kind != "branch_summary" }),
               case var .group(prevGroup) = result.last,
               (prevGroup.turnId == nil || group.turnId == nil || prevGroup.turnId == group.turnId)
            {
                _ = result.popLast()
                prevGroup.commands.append(contentsOf: group.commands)
                prevGroup.mergedIds.append(group.id)
                prevGroup.mergedIds.append(contentsOf: group.mergedIds)
                if group.kind == "tool" { prevGroup.kind = "tool" }
                if prevGroup.turnId == nil { prevGroup.turnId = group.turnId }
                if group.running { prevGroup.running = true }
                prevGroup.failedCount += group.failedCount
                result.append(.group(prevGroup))
                continue
            }
            flush()
            switch entry {
            case let .item(item, key, sourceIds):
                result.append(.item(item: item, key: key, sourceIds: sourceIds))
            case let .group(group):
                result.append(.group(group))
            }
        }
        flush()
        return result
    }

    private static func promote(_ items: [ClaudeEventRenderItem]) -> [ClaudeRenderItem] {
        items.map { entry in
            switch entry {
            case let .item(item, key, sourceIds): .item(item: item, key: key, sourceIds: sourceIds)
            case let .group(group): .group(group)
            case let .metadata(meta): .metadata(meta)
            }
        }
    }

    private static func groupTurn(
        _ events: [ClaudeHistoryEvent],
        turnId: String,
        ended: Bool,
        recordedOnly: Bool
    ) -> [ClaudeRenderItem] {
        let entries = ExecutionGroupingEngine.groupClaudeEvents(events, recordedOnly: recordedOnly)
        let questionIds = Set(events.filter { $0.role == "AskUserQuestion" }.map(\.id))
        var output: [ClaudeRenderItem] = []
        var finalIndex = -1
        for (idx, entry) in entries.enumerated() {
            if case let .item(item, _, _) = entry, item.assistantPhase == "final" {
                finalIndex = idx
            }
        }

        var pending: [ExecutionRenderItem<ClaudeHistoryEvent>] = []
        let flush = { (completed: Bool) in
            guard !pending.isEmpty else { return }
            let segment = pending
            pending = []
            if segment.allSatisfy({
                if case let .item(item, _, _) = $0 { return isAutomatic(item) }
                return false
            }) {
                output.append(contentsOf: promote(foldAutomatic(segment)))
                return
            }
            let commands = segment.flatMap { entry -> [ExecutionCommand] in
                if case let .group(g) = entry { return g.commands }
                return []
            }
            let processEvents = segment.compactMap { entry -> ClaudeHistoryEvent? in
                if case let .item(item, _, _) = entry { return item }
                return nil
            }
            let sourceIds = segment.flatMap { entry -> [String] in
                switch entry {
                case let .item(_, _, sids): sids
                case let .group(g): g.commands.flatMap(\.sourceIds)
                }
            }
            let closed = ended || completed || processEvents.contains { $0.kind == "failure" }
            let pendingEvent = { (ev: ClaudeHistoryEvent) -> Bool in
                !recordedOnly && !closed && ExecutionGroupingEngine.executionStatus(ev.status) == .running
            }
            let needsReply = !closed && commands.contains { cmd in
                cmd.status == .running && cmd.sourceIds.contains { questionIds.contains($0) }
            }
            let needsPermission = processEvents.contains { $0.kind == "permission_request" && pendingEvent($0) }
            let firstSid = sourceIds.first ?? "0"
            let stateKey = "claude-process:\(turnId):\(firstSid)"
            let failedCommands: Int = commands.filter { $0.status == .failed }.count
            let failedProcessEvents: Int = processEvents.filter { ExecutionGroupingEngine.executionStatus($0.status) == .failed }.count
            let failedCount: Int = failedCommands + failedProcessEvents
            let isRunning = !closed && !needsReply && !needsPermission
                && (commands.contains { $0.status == .running } || processEvents.contains(where: pendingEvent))
            output.append(.process(ClaudeProcessGroup(
                id: "claude-process[\(turnId)][\(firstSid)]",
                stateKey: stateKey,
                turnId: turnId,
                sourceIds: sourceIds,
                entries: foldAutomatic(segment),
                segmentCount: processEvents.count,
                toolCount: commands.count,
                failedCount: failedCount,
                running: isRunning,
                completed: !recordedOnly && completed,
                recordedOnly: recordedOnly,
                needsReply: needsReply,
                needsPermission: needsPermission,
                hasPermission: processEvents.contains { $0.kind == "permission_request" }
            )))
        }

        for (index, entry) in entries.enumerated() {
            switch entry {
            case .group:
                pending.append(entry)
            case let .item(item, _, _):
                if isProcess(item) {
                    pending.append(entry)
                } else {
                    flush(finalIndex >= index)
                    output.append(contentsOf: promote(foldAutomatic([entry])))
                }
            }
        }
        flush(false)
        return output
    }

    static func groupClaudeProcesses(_ events: [ClaudeHistoryEvent], recordedOnly: Bool = false) -> [ClaudeRenderItem] {
        var output: [ClaudeRenderItem] = []
        var turn: String?
        var hasTurn = false
        var pending: [ClaudeHistoryEvent] = []

        let flush = { (ended: Bool) in
            guard !pending.isEmpty else { return }
            if let turn, !turn.isEmpty {
                output.append(contentsOf: groupTurn(pending, turnId: turn, ended: ended, recordedOnly: recordedOnly))
            } else {
                output.append(contentsOf: promote(foldAutomatic(ExecutionGroupingEngine.groupClaudeEvents(pending, recordedOnly: recordedOnly))))
            }
            pending = []
        }

        for event in events {
            if !hasTurn || event.turnId != turn {
                if hasTurn { flush(true) }
                turn = event.turnId
                hasTurn = true
            }
            if event.kind == "user_message" || event.kind == "compaction" || event.kind == "branch_summary" {
                flush(true)
                output.append(contentsOf: promote(foldAutomatic(ExecutionGroupingEngine.groupClaudeEvents([event], recordedOnly: recordedOnly))))
            } else {
                pending.append(event)
            }
        }
        flush(false)
        return output
    }
}

// MARK: - In-Memory Activity Disclosure Store (Cleared on Relaunch)

/// Explicit open/closed choices by session scope and activity identity. Each scope has its own bounded
/// set and revision, so one session can neither push out nor invalidate another session's choices.
@MainActor
final class ActivityDisclosureStore {
    static let maxEntriesPerScope = 2000
    static let maxScopes = 100
    static let shared = ActivityDisclosureStore()

    private struct Entry {
        var open: Bool
        var seq: UInt64
    }

    @MainActor
    private final class ScopeState {
        var values = BoundedLRUCache<String, Entry>(maxEntries: maxEntriesPerScope)
        var revision: UInt64 = 0
    }

    private var scopes = BoundedLRUCache<String, ScopeState>(maxEntries: maxScopes)
    private var nextSeq: UInt64 = 0

    init() {}

    /// Changes whenever a choice in `scope` changes; never repeats, even after the scope was evicted.
    func revision(scope: String) -> UInt64 {
        scopes.peek(scope)?.revision ?? 0
    }

    func isOpen(
        scope: String,
        stateKey: String,
        aliases: [String] = [],
        initiallyOpen: Bool
    ) -> Bool {
        guard let values = scopes.peek(scope)?.values else { return initiallyOpen }
        var latest: Entry?
        var minSeq: UInt64 = .max
        var hasOpen = false
        for candidate in [stateKey] + aliases where !candidate.isEmpty {
            guard let entry = values.peek(candidate) else { continue }
            if entry.open { hasOpen = true }
            if entry.seq < minSeq { minSeq = entry.seq }
            if let current = latest {
                if entry.seq > current.seq || (entry.seq == current.seq && entry.open && !current.open) {
                    latest = entry
                }
            } else {
                latest = entry
            }
        }
        guard let latest else { return initiallyOpen }
        if minSeq < latest.seq && hasOpen {
            return true
        }
        return latest.open
    }

    func setOpen(
        scope: String,
        stateKey: String,
        aliases: [String] = [],
        isOpen: Bool
    ) {
        nextSeq &+= 1
        let state = scopes.value(forKey: scope) ?? ScopeState()
        let entry = Entry(open: isOpen, seq: nextSeq)
        for candidate in ProcessGroupingEngine.uniqueStrings([stateKey] + aliases) {
            state.values.setValue(entry, forKey: candidate)
        }
        state.revision = nextSeq
        scopes.setValue(state, forKey: scope)
    }
}
