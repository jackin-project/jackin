// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import os

enum LogTag: String, Sendable {
    case refresh
    case cache
    case config
    case statusItem = "statusitem"
    case lifecycle
    case notifications
}

enum AppLog {
    enum Privacy: Equatable, Sendable {
        case `public`
        case `private`
    }

    struct Entry: Equatable, Sendable {
        let tag: String
        let privacy: Privacy
        let text: String
    }

    private final class EntryBox: @unchecked Sendable {
        private let lock = NSLock()
        private var entries: [Entry] = []

        func append(_ entry: Entry) {
            lock.lock()
            entries.append(entry)
            lock.unlock()
        }

        func snapshot() -> [Entry] {
            lock.lock()
            defer { lock.unlock() }
            return entries
        }
    }

    static let subsystem = "com.jackin-project.usage"

    private enum Level {
        case error, warn, notice, info, debug

        var osType: OSLogType {
            switch self {
            case .error: .error
            case .warn, .notice: .default
            case .info: .info
            case .debug: .debug
            }
        }

        var setting: LogLevelSetting {
            switch self {
            case .error: .error
            case .warn: .warn
            case .notice, .info: .info
            case .debug: .debug
            }
        }
    }

    private static let loggerLock = NSLock()
    private nonisolated(unsafe) static var loggers: [String: Logger] = [:]
    private static let scrubberLock = NSLock()
    private nonisolated(unsafe) static var scrubber = AccountConcealment.accounts.scrubber(labels: [])
    private static let observerLock = NSLock()
    private nonisolated(unsafe) static var observers: [UUID: @Sendable (Entry) -> Void] = [:]

    static func bootstrap() {
        info(.config, "Jackin Usage \(AppInfo.version) starting")
    }

    static func conceal(labels: [String]) {
        scrubberLock.lock()
        defer { scrubberLock.unlock() }
        let known = Set(scrubber.labels)
        scrubber = scrubber.adding(labels.filter { !known.contains($0) })
    }

    static func redacted(_ message: String) -> String {
        scrubberLock.lock()
        let current = scrubber
        scrubberLock.unlock()
        return ScrubbedText.capped(current.masked(LogRedaction.redacting(Array(message.unicodeScalars))))
    }

    private static func addObserver(_ observer: @escaping @Sendable (Entry) -> Void) -> UUID {
        let id = UUID()
        observerLock.withLock {
            observers[id] = observer
        }
        return id
    }

    private static func removeObserver(_ id: UUID) {
        _ = observerLock.withLock {
            observers.removeValue(forKey: id)
        }
    }

    static func captureLogs(_ body: () async throws -> Void) async rethrows -> [Entry] {
        let box = EntryBox()
        let id = addObserver { box.append($0) }
        defer { removeObserver(id) }
        try await body()
        return box.snapshot()
    }

    static func error(_ tag: LogTag, _ message: @autoclosure () -> String, privacy: Privacy = .private) {
        emit(.error, tag.rawValue, privacy: privacy, message)
    }

    static func warn(_ tag: LogTag, _ message: @autoclosure () -> String, privacy: Privacy = .private) {
        emit(.warn, tag.rawValue, privacy: privacy, message)
    }

    static func info(_ tag: LogTag, _ message: @autoclosure () -> String, privacy: Privacy = .public) {
        emit(.info, tag.rawValue, privacy: privacy, message)
    }

    static func notice(_ tag: LogTag, _ message: @autoclosure () -> String, privacy: Privacy = .public) {
        emit(.notice, tag.rawValue, privacy: privacy, message)
    }

    static func debug(_ tag: LogTag, _ message: @autoclosure () -> String, privacy: Privacy = .public) {
        emit(.debug, tag.rawValue, privacy: privacy, message)
    }

    private static func emit(_ level: Level, _ tag: String, privacy: Privacy, _ message: () -> String) {
        let includeLog = LogLevelSetting.current.includes(level.setting)
        observerLock.lock()
        let activeObservers = Array(observers.values)
        observerLock.unlock()
        guard includeLog || !activeObservers.isEmpty else { return }
        let text = redacted(message())
        if !activeObservers.isEmpty {
            let entry = Entry(tag: tag, privacy: privacy, text: text)
            for observer in activeObservers {
                observer(entry)
            }
        }
        guard includeLog else { return }
        switch privacy {
        case .public:
            logger(for: tag).log(level: level.osType, "[\(tag, privacy: .public)] \(text, privacy: .public)")
        case .private:
            logger(for: tag).log(level: level.osType, "[\(tag, privacy: .public)] \(text, privacy: .private)")
        }
    }

    private static func logger(for tag: String) -> Logger {
        loggerLock.lock()
        defer { loggerLock.unlock() }
        if let existing = loggers[tag] { return existing }
        let logger = Logger(subsystem: subsystem, category: tag)
        loggers[tag] = logger
        return logger
    }
}
